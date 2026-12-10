Radia's workspace crates each own their state, and no crate reaches into another's. `apps/viewer` is the only crate that knows about all the others, and it translates between them.

## Crates

| Crate | Owns | Must not depend on |
| --- | --- | --- |
| `apps/viewer` (`radia`) | Binary, window, input, camera navigation, settings, egui UI, profiler UI, capture store and PNG worker, benchmark, log ring buffer, MCP bridge | `rmcp`, `axum`, `tokio` directly |
| `crates/assets` | The on-disk asset cache: product files with a checked header and BLAKE3 hash, crash-safe writes, source stamps, eviction by last use | `render`, `wgpu`, `world`, `egui`, `mcp` |
| `crates/cvars` | Console variable registry: typed declarations, cfg defaults, scalability groups, presets and layers | `render`, `wgpu`, `world`, `egui`, `winit`, `mcp` |
| `crates/world` | `hecs` world, `Object`, `Model`, validated `Transform`, `ObjectId`, `MeshKey`, `MaterialKey`, scene entities (`Id` index, `Tag`, parents and cached world matrices) spawned from an `assets::SceneFile` | `render`, `wgpu`, `winit`, `egui`, `mcp`, `profiler` |
| `crates/render` | `wgpu` device and surface, render thread, render graph, texture pool, GPU memory budgets, PBR renderer, shaders and dev hot-reload, overlay host, GPU timestamps, capture readback | `world`, `egui`, `winit`, `mcp` |
| `crates/profiler` | Thread-local CPU scopes, `GpuMarker` and `GpuTimes`, 2,000-frame history, `hierarchy` rollup, `Summary` statistics, OS RAM | `wgpu`, `egui`, `winit`, `mcp` |
| `crates/mcp` | HTTP server (`rmcp`, `axum`, `hyper`), request security, request queue, concurrency and timeout limits, typed tool schemas | `world`, `render`, `wgpu`, `winit`, `egui` |

## Dependencies between crates

- `apps/viewer` depends on `assets`, `world`, `render`, `cvars`, `profiler` and `mcp`.
- `render` depends on `cvars` and `profiler`.
- `cvars` depends on no other Radia crate.
- `world` depends on `assets` for the scene types it spawns, and `assets` depends on no other Radia crate.
- `render` and `mcp` depend on neither `world` nor each other.

`apps/viewer` does the translating. `apps/viewer/src/scene.rs` turns the `world::World` into `render::SceneData`, and `apps/viewer/src/mcp_bridge/` turns each `mcp::Request` into viewer, render or profiler actions.

## Conventions

| Topic | Convention |
| --- | --- |
| Coordinates | Right-handed, Y-up, meters, forward is `-Z` |
| Depth | Infinite reversed-Z: `Depth32Float`, clear to `0.0`, compare `GreaterEqual`, near plane `Camera::NEAR = 0.05` m |
| Scene color | Linear HDR `Rgba16Float` with physical exposure (`EV100`). The sun is in lux; ambient and background are in cd/m² |
| Display | Tone-mapped to `Rgba8Unorm` with AgX or Khronos PBR Neutral |
| Positions | `f32`, at most 10 km from the origin (`world::MAX_DISTANCE`) |
| GPU memory | 4.5 GiB total target, sized for the RTX 2060 (6 GB) |

## Camera controls

`apps/viewer/src/navigation.rs` owns the camera, and `input.rs` turns window events into its one state: `Idle`, `Fly`, `Zoom` or `Pan`. The button that starts an action owns it until it's released.

- **Flynav** (right mouse) follows Unity's Scene view flythrough: 9 m/s times a speed setting, growing 1.8 times per second while a key is held, easing out over 0.4 s. Velocity and distance are solved exactly per step, so the frame rate doesn't change the motion.
- **Zoom** (Alt, then right mouse) matches `view3d.zoom` in Blender's Industry Compatible keymap with its default settings. Blender is GPL, so match its behavior and never copy its code.
- **Pan** is middle mouse. Raw `DeviceEvent::MouseMotion` drives every action, and the pointer wraps at the window edges instead of being locked.
- Keys are tracked by physical position, so WASD works on any layout. Losing focus releases the mouse and stops movement.

## Build modes

| | Debug (`cfg(debug_assertions)`) | Release |
| --- | --- | --- |
| Slang | Compiled at startup and hot-reloaded | Compiled by `build.rs` and embedded |
| MCP | Starts on `127.0.0.1:47100/mcp` | Starts only with `--mcp` |
| `--headless` | Hides the window and renders off-screen on demand | Ignored |

## Projects

A project is a folder with exactly one `.proj` file, a YAML manifest with a `Title` (at most 128 bytes) and a `StartupScene` path relative to the folder. The manifest is at most 64 KiB, and aliases, anchors, merge keys, several documents and unknown fields are errors. `assets::Project::open` validates all of it before the viewer uses the project, and it accepts the folder or the `.proj` file.

The project folder is the boundary for scenes: `open_scene` and the scene list only reach `.scn` files and models inside it. `StartupScene` names a `.scn` file, and it opens when Radia starts without `--scene` (short form `-s`).

`--proj <folder or .proj>` (short form `-p`) picks the project. Without it, every build opens the most recent entry in `recent_projects.json` in the cache folder (10 entries, 64 KiB). With no usable entry, Radia shows the built-in test scene and "No project open" in the side panel. An explicit `--proj` that fails to open is fatal; a failing recent project only logs.

The side panel's **Open project…** button picks a folder through the OS dialog, and **Recent projects** reopens an entry. The dialog runs on its own thread, so Radia keeps drawing and cancelling changes nothing. The scene files thread then validates the folder, rescans the asset registry and reads the startup scene, and it replaces the open project only when all three succeed. A failure shows its error in the panel and keeps the current project and scene.

## Asset IDs

Each glTF (`.gltf`, `.glb`) and HDR sky (`.hdr`, `.exr`) in a project has a sidecar `<file>.<ext>.meta`: YAML with `Id`, a UUID v4, and `Import`, the import settings, which are empty for now. The file is at most 16 KiB, aliases, anchors, merge keys and unknown fields are errors, and the `.meta` is committed and moves with its file. `assets::AssetRegistry::scan` builds the ID-to-path and path-to-ID maps on the scene files thread when a project opens. It reaches at most 65,536 assets and 16 folder levels, and it doesn't follow symlinks.

| Case | Result |
| --- | --- |
| No `.meta` | The scan creates one and logs it. Headless runs never write `.meta` files, so those assets have no ID until a normal run creates one |
| `.meta` can't be created | That asset has no ID and one error is logged. The project still opens |
| Damaged `.meta` | That asset has no ID and the error names the file. The file is never overwritten, because that would destroy an ID that scenes use |
| Same `Id` in two files | Any reference to that ID fails and names both paths. Delete the `.meta` of the copy and reopen the project |

A new `.meta` is written to a temporary file and hard-linked into place, so two Radia instances can't overwrite each other, and the one that loses rereads the winner's file. A folder that doesn't support hard links can't get new `.meta` files. Cache keys stay content-addressed: an ID only resolves to a path, and `Import` settings feed the product key's settings bytes.

A scene refers to models and the HDR sky by ID, and the registry resolves each ID to a file. An ID with no asset fails that model or sky with an error in the scene's error list, and the other models load.

## Scenes

A scene is a `.scn` YAML file in the project: `SceneId`, `SceneName` and a list of entities, each with a UUID `Id` and optional `Tag`, `Transform`, `Mesh`, `Camera`, `DirectionalLight`, `HdriSky` and `Parent`. The file is at most 16 MiB with at most 32,768 entities, 16 levels of YAML depth and 64 parents in a chain, and aliases, anchors, merge keys and unknown fields are errors. `assets::read_scene` validates the file and resolves every `MeshId` and `SkyId` through the registry, and `world::PreparedScene` validates and composes the world matrices before anything touches the live world. An invalid scene changes nothing.

- **Views.** Each `Camera` entity is a view, with the main camera first and at most 64 views. They come from the entities, never from the cache or from glTF cameras.
- **Environment.** The first `DirectionalLight` and `HdriSky` set the `env.sun.*` and `env.hdri.*` cvars on the Scene layer, which the registry replaces atomically when the scene opens. A scene with no `HdriSky` uses the physically based sky.
- **Compiled world.** Models import once per asset and are placed once per `Mesh` entity. The compiled-world product is keyed on each placement's model product key and world matrix, so moving or changing a model entity rebuilds it and changing a camera or the sun doesn't.

## Other docs

- [data-flow.md](data-flow.md): threads, the frame handoff between main and render, off-screen mode, device-loss recovery and shutdown.
- [rendering.md](rendering.md): render passes, render graph, texture pool, GPU memory budgets, shaders, overlays and capture readback.
- [profiling.md](profiling.md): CPU and GPU timing, memory sampling, history, summaries, the profiler window and benchmark mode.
- [mcp.md](mcp.md): the MCP server, its security limits, tools, errors and the capture store.
- [cvars.md](cvars.md): console variable names, declarations, cfg defaults, scalability groups and layers.
