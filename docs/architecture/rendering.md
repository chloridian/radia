`crates/render` owns all `wgpu` state and runs only on the render thread. This doc covers the passes in a frame, the render graph and texture pool, GPU memory budgets, shaders, overlay isolation and capture readback.

## Passes

`Renderer::encode` builds a new `Graph` every frame and records its passes inside the `ViewerLoop` debug group.

| Pass                | `GpuCategory`    | Writes                                                                                        | Reads         | What it does                                                                                          |
| ------------------- | ---------------- | --------------------------------------------------------------------------------------------- | ------------- | ----------------------------------------------------------------------------------------------------- |
| `DrawOpaqueObjects` | `Opaque`         | `scene color` (`Rgba16Float`, or `R32Float` in the Brightness view), `depth` (`Depth32Float`) |               | Reversed-Z GGX/Smith PBR or a debug view, with separate pipelines for normal and mirrored-scale faces |
| `ToneMap`           | `PostProcessing` | `display` (`Rgba8Unorm`)                                                                      | `scene color` | AgX or Khronos PBR Neutral                                                                            |
| `FinalBlit`         | `Others`         | `window` (`Bgra8Unorm` or `Rgba8Unorm`)                                                       | `display`     | Letterboxed copy, with the viewport clamped inside the target                                         |

After the graph, `OverlayHost` records `DrawOverlay` (`Ui`) onto the window target. If the F12 profiler window has changed, `ProfilerWindow` records `DrawProfilerWindow` (`Ui`) in the same submission. The viewer redraws the profiler window at most every 33 ms (`REDRAW`).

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
- A zero-sized surface is never configured. On Windows, Radia can't tell when another window covers it, so it keeps drawing until it's hidden or minimized.

## Render graph and texture pool

`Graph::plan` validates the whole frame before it touches GPU state. It checks `MAX_PASSES = 256`, `MAX_TEXTURES = 1024` and the device's `max_texture_dimension_2d`. It rejects textures from another graph, reads before writes, a pass that reads and writes the same texture, duplicate targets, targets with mismatched sizes or sample counts, and empty passes.

`Graph::plan` then computes the first and last pass that uses each temporary texture, and packs textures whose lifetimes don't overlap and whose `SlotDesc` matches into the same pool slot. `just bench -p render` measures planning.

`TexturePool` keeps each `wgpu::Texture` and its `TextureView` across frames. It adds `COPY_SRC` to single-sample textures so captures can read them, and frees a texture after 120 unused frames or when its size no longer matches.

`Renderer` caches the `ToneMap` and `FinalBlit` bind groups by `PooledTextureId` and evicts an entry when `TexturePool` frees its texture. It also caches an `Arc<GraphSnapshot>` keyed by render size, window size, window format, debug view and wireframe, so the MCP `list_resources` tool allocates nothing on steady frames.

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

Six WGSL files make up every program: `common.wgsl`, `brdf.wgsl`, `opaque.wgsl`, `fullscreen.wgsl`, `tone_map.wgsl` and `copy.wgsl`. Programs are concatenations of these files. `Source::locate` maps a line in a program back to its file, line and column, so compiler errors point at the right place.

`ShaderError` strips the `naga` and `codespan_reporting` source excerpts and caps message length, so WGSL source never reaches logs, the UI or MCP.

`ErrorScope` catches `Validation`, `OutOfMemory` and `Internal` errors around shader and pipeline creation, so a broken edit never replaces working pipelines. Capture readback uses it too.

In debug builds, `Reloader` polls the six files every 250 ms on the `Shader Reload` thread. A file over 1 MiB or with invalid UTF-8 is a `ShaderError`. An unreadable file gets a 2-second grace period (`UNREADABLE_LIMIT`), and a change counts only after two identical reads in a row. It builds pipelines off the render thread and publishes the newest result to one `Mutex<Option<Reload>>` slot. `ToRender::CheckShaders` runs a check now, and `ToRender::SetShaderReloadPaused` pauses polling during benchmarks.

In release builds, `Sources::built_in()` embeds the WGSL with `include_str!`, and `Reloader` isn't compiled.

## Overlay isolation

`OverlayHost` runs every `Overlay` callback (`record`, `rebuild`, `apply`, `draw`, `finish`) inside `catch_unwind`. After a panic, it rebuilds the overlay once per `DeviceGeneration`. A second panic moves it to `State::Hidden` for good, and the scene keeps rendering.

`TextureCopies` in `apps/viewer` keeps a 64 MiB CPU copy of the egui textures. It delays frees until `finish`, so `rebuild` always has every texture the frame needs.

## Capture readback

`CaptureSlot` runs one readback at a time and returns `CaptureError::Busy` for a second one.

1. It checks the 256-byte row-aligned size against `MAX_READBACK_BYTES = 64 MiB`, then reserves `MemoryCategory::CaptureReadback`.
2. `Graph::record` inserts `copy_texture_to_buffer` right after the last pass that writes the target, before its pool slot can be reused.
3. `map_async` runs after the submission.
4. `CaptureSlot::poll` strips the row padding, unmaps the buffer, releases the reservation and sends `FromRender::CaptureDone`.
