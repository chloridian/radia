`crates/render` owns all `wgpu` state and runs only on the render thread. This doc covers the passes in a frame, the render graph and texture pool, GPU memory budgets, shaders, overlay isolation and capture readback.

## Passes

`Renderer::encode` builds a new `Graph` every frame and records its passes inside the `ViewerLoop` debug group.

| Pass              | `GpuCategory`    | Writes                                                                                        | Reads         | What it does                                                                                          |
| ----------------- | ---------------- | --------------------------------------------------------------------------------------------- | ------------- | ----------------------------------------------------------------------------------------------------- |
| `AoPackDepthNormal` | `GlobalIllumination` |                                                                                           | `depth`, `depth normals` | Packs full-res linear view depth and octahedral view normal into a 4-mip `R32Uint` pyramid |
| `AoTrace`         | `GlobalIllumination` |                                                                                           |               | Full-res Visibility Bitmask AO (Therrien et al. 2023) computing finite-thickness 32-bit horizon occlusion and bent normals (`Rgba8Unorm`) |
| `AoUpsample`      | `GlobalIllumination` |                                                                                           | `depth`, `depth normals`, `velocity` | Full-res 5-tap cross bilateral filter and velocity-reprojected temporal accumulation of AO and bent normals (`Rgba8Unorm`) |
| `ScreenSpaceShadows` | `ShadowsAndDepth` | `contact_shadows` (`R8Unorm`)                                                              | `depth`       | Bend wavefront screen-space contact shadows with a world-space length cap (`r.shadow.contact.length`) |
| `ShadowDenoise`   | `ShadowsAndDepth` | `shadow denoised` (`R32Float`)                                                                | `depth`, `depth normals` | Tile-classified 3x3 edge-aware bilateral filter over the `ShadowTaa` output, skipping uniformly lit or shadowed 8x8 tiles |
| `CloudShadow`     | `ShadowsAndDepth` |                                                                                               |               | Orthographic `256x256` cloud shadow map aligned to the sun with texel snapping (`Lit`, procedural sky, and `Clouds` entity only) |
| `OpaquePass`      | `Opaque`         | `scene color` (`Rgba16Float`, or `R32Float` in the Brightness view), `depth` (`Depth32Float`) | `contact_shadows`, `shadow denoised` | Reversed-Z GGX/Smith PBR with post-denoise contact shadow compositing, Chan 2018 micro-shadowing, or a debug view, with separate pipelines for normal and mirrored-scale faces |
| `CloudTrace`      | `Other`          |                                                                                               | `depth`       | Half-res volumetric cloud raymarch (48 uniform steps) with STBN jitter and reversed-Z opaque early-out (`Lit`, procedural sky, and `Clouds` entity only) |
| `CloudReproject`  | `Other`          |                                                                                               |               | Half-res temporal reprojection with 3x3 variance clipping blending history and fresh trace (`Lit`, procedural sky, and `Clouds` entity only) |
| `SkyPass`         | `Other`          | `scene color` (`Rgba16Float`)                                                                 | `depth`       | Procedural Hillaire sky with scene-driven celestial body discs (lit spectral limb-darkened + aureole, or unlit) and composited volumetric clouds, or equirectangular HDRI (`Lit` only) |
| `TaaPass`         | `PostProcessing` |                                                                                               | `scene color`, `depth`, `velocity` | Frame-wide HDR temporal anti-aliasing with 16-sample Halton(2, 3) projection jitter, 3x3 closest-depth velocity dilation, 5-tap Catmull-Rom history sampling, and Karis-tonemapped YCoCg variance clipping (`Lit` and `r.anti_aliasing taa` only) |
| `ExposureHistogram` | `PostProcessing` |                                                                                             | `scene color` (or TAA history) | Builds a 64-bin log-luminance histogram over `[-8, 20]` EV100 with center-weighted or average metering (`Lit` and `r.exposure.mode auto` only) |
| `ExposureAdapt`   | `PostProcessing` |                                                                                               |               | Computes trimmed-mean target EV100, applies asymmetric exponential eye adaptation, writes post-exposure scale, and clears the histogram (`Lit` and `r.exposure.mode auto` only) |
| `BloomDownsample` | `PostProcessing` | `bloom mip 0..N` (`Rgba16Float`)                                                              | `scene color` (or TAA history) / `bloom mip k-1` | 13-tap Jimenez downsample pyramid; mip 0 applies auto-exposure scale, soft-knee threshold, NaN/Inf clamp, soft peak compression, and partial Karis average (`Lit` only) |
| `LensFlarePass`   | `PostProcessing` | `lens flare` (quarter-res `Rgba16Float`)                                                      | `depth`       | Analytic sun starburst, hexagonal bokeh ghosts, and chromatic halo with reversed-Z depth occlusion (`Lit` only, toggleable) |
| `BloomUpsample`   | `PostProcessing` | `bloom mip N-2..0` (`Rgba16Float`)                                                            | `bloom mip k+1` | 3x3 tent filter with energy-conserving scatter blend up the bloom pyramid (`Lit` only)              |
| `ToneMappingPass` | `PostProcessing` | `window` (`Bgra8Unorm` or `Rgba8Unorm`) at 1:1 scale, or `display` (`Rgba8Unorm`) when scaled or capturing `display` | `scene color` (or TAA history), `bloom mip 0`, `lens flare` | Applies optional 5-tap Karis-space CAS sharpening (`r.taa.sharpness`), auto-exposure scale, energy-conserving bloom mix, and additive lens flare before AgX or Khronos PBR Neutral |
| `OutputPass`      | `Other`          | `window` (`Bgra8Unorm` or `Rgba8Unorm`)                                                       | `display`     | Letterboxed copy, with the viewport clamped inside the target (skipped when rendering 1:1 without a `display` capture) |

After the graph, `OverlayHost` records `OverlayPass` (`Ui`) onto the window target. If the F12 profiler window has changed, `ProfilerWindow` records `ProfilerWindow` (`Ui`) in the same submission. The viewer redraws the profiler window at most every 33 ms (`REDRAW`).

Before the graph, `Renderer::encode` records one-shot tileable cloud noise generation (`CloudNoiseShape`, `CloudNoiseDetail`, `CloudNoiseWeather`, ~8.4 MiB in `MemoryCategory::Textures`) on the first frame with clouds, sun shadow cascades (`SunShadowCull` and `SunShadowCascade0..N` directly into one `Depth16Unorm` array with texel snapping, scene-AABB depth clamping, and alternating far-cascade updates for cascades 2 and 3), atmosphere LUT updates (`SkyTransmittance`, `SkyMultiscatter`, `SkyView`, and a 2D sequential depth march in `SkyAerialPerspective`), and sky IBL updates (`IblBrdfLut`, `IblEnvCapture`, `IblDownsample`, `IblPrefilter`, `IblIrradianceSh`). `IblEnvCapture` writes mip 0 of a dedicated `source_cube`, copies it to `env_cube` mip 0, and `IblDownsample` builds a 6-mip box-filtered chain for mip-filtered importance sampling in `IblPrefilter` and Hanning-windowed SH projection in `IblIrradianceSh`. Procedural sky IBL includes a coarse cloud march when a `Clouds` entity is active, runs a full rebuild on startup, HDRI swaps, cloud toggles, device recovery, or sun jumps over 5°, and time-slices across frames (3 capture faces, the downsample chain, one prefilter mip, or SH projection per frame) during continuous sun motion or cloud wind drift.

## Window surface

`WindowSurface` in `surface.rs` owns the surface configuration on the render thread.

| Setting   | Present mode                                                       | `desired_maximum_frame_latency`                                                       |
| --------- | ------------------------------------------------------------------ | ------------------------------------------------------------------------------------- |
| Vsync on  | `Fifo`                                                             | 2                                                                                     |
| Vsync off | The first of `Immediate`, `Mailbox` or `Fifo` the surface supports | 2, or 3 for `Mailbox`, because Vulkan limits `Mailbox` to twice the refresh rate at 2 |

- **An image dropped without presenting marks the surface as needing a reconfigure**, and no image is taken until a `configure` at a valid size succeeds. On Vulkan, `wgpu` doesn't return dropped images, so skipping this runs the window out of images.
- `configure` doesn't return errors, so it runs inside an `ErrorScope`, followed by a device-loss check. An image is only requested after a configure that worked.
- `Suboptimal` presents, then reconfigures. `Outdated` reconfigures on the next frame. `Lost` asks the main thread for a new surface, because only the main thread can create one.
- Validation errors are checked for device loss first, because a lost device can report `Validation`. After three in a row, the surface is replaced once. Three more are fatal.
- A zero-sized surface is never configured. On Windows, the viewer can't tell when another window covers it, so it keeps drawing until it's hidden or minimized.

## Render graph and texture pool

`Graph::plan` validates the whole frame before it touches GPU state. It checks `MAX_PASSES = 256`, `MAX_TEXTURES = 1024` and the device's `max_texture_dimension_2d`. It rejects textures from another graph, reads before writes, a pass that reads and writes the same texture, duplicate targets, targets with mismatched sizes or sample counts, and empty passes.

`Graph::plan` then computes the first and last pass that uses each temporary texture, and packs textures whose lifetimes don't overlap and whose `SlotDesc` matches into the same pool slot. `just bench -p render` measures planning.

`TexturePool` keeps each `wgpu::Texture` and its `TextureView` across frames. It adds `COPY_SRC` to single-sample textures so captures can read them, and frees a texture after 120 unused frames or when its size no longer matches.

`Renderer` caches the `ToneMappingPass` and `OutputPass` bind groups by `PooledTextureId` and evicts an entry when `TexturePool` frees its texture. It also caches an `Arc<GraphSnapshot>` keyed by render size, window size, window format, debug view and wireframe, so the MCP `list_resources` tool allocates nothing on steady frames.

## GPU memory budgets

`GpuMemory` reserves bytes before creating any `wgpu` resource. It releases them only after the last submission that used the resource finishes (`Submissions::completed()`).

| `MemoryCategory`  | Limit                      | Holds                                           |
| ----------------- | -------------------------- | ----------------------------------------------- |
| `RenderTargets`   | 768 MiB                    | Pooled graph textures and the off-screen target |
| `Scene`           | 64 MiB                     | Vertex, index, object and material buffers      |
| `CaptureReadback` | 64 MiB                     | The one in-flight `MAP_READ` staging buffer     |
| `SceneUploads`    | 64 MiB                     | Staging buffers for scene uploads               |
| `OtherUploads`    | 64 MiB                     | Other staging uploads                           |
| `Overlay`         | 64 MiB                     | egui font and UI textures                       |
| All categories    | `min(OS budget, 4608 MiB)` | Total cap                                       |

When `TexturePool` gets a `MemoryError`, it evicts unused targets, advances completed submissions, waits up to 1 s for the GPU (`PollType::Wait`) and retries once.

## Shaders

Shaders are Slang, and only `.slang` files are in git. `crates/render/shaders/` holds the shared modules (`common`, `brdf`, `shadows`, `atmosphere`, `clouds`, `ao`, `culling`, `fullscreen`, `noise`) and `passes/`, where each file is one program with its entry points. A program imports modules by name. Every global carries an explicit `[[vk::binding(binding, group)]]` that must match the hand-written bind group layouts in Rust. The `noise` module samples two embedded `128x128x64` 3D spatio-temporal blue noise (STBN) textures (`R8Unorm` scalar and `Rg8Unorm` vec2, 3 MiB total in `MemoryCategory::Textures`).

`slangc` translates each program to WGSL for `wgpu`. `build.rs` finds it through `SLANGC`, else `.tools/slang/<version>/bin/slangc`, and fails unless its version equals the first line of `crates/render/slang-version.txt`. `just slang` installs that version and checks its archive hash. `build.rs` also generates one `Program` constant per pass file, so adding a pass file adds a program. In debug builds, `build.rs` doesn't watch the passes directories; after adding or removing a pass file, touch `build.rs` or change `slang-version.txt`.

Three fixes apply to every compiled program (`wgsl_fixes`): prepend `enable wgpu_binding_array;` when it uses a binding array, mark the vertex-output `@builtin(position)` `@invariant`, and restore `texture_storage_2d<r8unorm|rg8unorm|r16float, write>` when Slang's WGSL backend warns that it fell back to `rgba32float`. A binding array of plain `array<texture_` is an error.

`naga` emits an invalid SPIR-V size query for `textureNumLayers` on a storage texture array, and Slang's `GetDimensions` on one always calls it. Use `storageArrayDimensions` from `common.slang` to read the size of a write-only storage array; it emits `textureDimensions` for WGSL.

`ShaderError` carries `slangc`'s parsed file, line, column and message, capped in length and count, and strips source excerpts, so shader source never reaches logs, the UI or MCP. `ErrorScope` catches `Validation`, `OutOfMemory` and `Internal` errors around shader and pipeline creation, so a broken edit never replaces working pipelines. Capture readback uses it too.

`shader/reflection_tests.rs` compiles every program with `-reflection-json` and compares each Slang uniform and storage struct with its `#[repr(C)]` Rust layout. A reflected buffer without a table entry fails the test, so a new buffer can't skip the check.

In debug builds, startup compiles every program in parallel, bounded by the CPU count. `Reloader` then polls the `.slang` files every 250 ms on the `Shader Reload` thread and recompiles only programs whose dependency list contains a changed file. A file over 1 MiB or with invalid UTF-8 is a `ShaderError`. An unreadable file gets a 2-second grace period (`UNREADABLE_LIMIT`), and a change counts only after two identical reads in a row. A `slangc` run that takes longer than 10 s is killed. It builds pipelines off the render thread and publishes the newest result to one `Mutex<Option<Reload>>` slot. `ToRender::CheckShaders` runs a check now, and `ToRender::SetShaderReloadPaused` pauses polling during benchmarks.

In release builds, `build.rs` compiles every program, applies the fixes and writes the WGSL for `include_str!`. `Reloader` isn't compiled.

## Overlay isolation

`OverlayHost` runs every `Overlay` callback (`record`, `rebuild`, `apply`, `draw`, `finish`) inside `catch_unwind`. After a panic, it rebuilds the overlay once per `DeviceGeneration`. A second panic moves it to `State::Hidden` for good, and the scene keeps rendering.

`TextureCopies` in `apps/viewer` keeps a 64 MiB CPU copy of the egui textures. It delays frees until `finish`, so `rebuild` always has every texture the frame needs.

## Capture readback

`CaptureSlot` runs one readback at a time and returns `CaptureError::Busy` for a second one.

1. It checks the 256-byte row-aligned size against `MAX_READBACK_BYTES = 64 MiB`, then reserves `MemoryCategory::CaptureReadback`.
2. `Graph::record` inserts `copy_texture_to_buffer` right after the last pass that writes the target, before its pool slot can be reused.
3. `map_async` runs after the submission.
4. `CaptureSlot::poll` strips the row padding, unmaps the buffer, releases the reservation and sends `FromRender::CaptureDone`.
