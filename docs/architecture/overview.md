Radia is five workspace crates. Each one owns its state, and no crate reaches into another's. `apps/viewer` is the only crate that knows about all the others, and it translates between them.

## Crates

| Crate | Owns | Must not depend on |
| --- | --- | --- |
| `apps/viewer` (`radia`) | Binary, window, input, camera navigation, settings, egui UI, profiler UI, capture store and PNG worker, benchmark, log ring buffer, MCP bridge | `rmcp`, `axum`, `tokio` directly |
| `crates/world` | `hecs` world, `Object`, `Model`, validated `Transform`, `ObjectId`, `MeshKey`, `MaterialKey` | `render`, `wgpu`, `winit`, `egui`, `mcp`, `profiler` |
| `crates/render` | `wgpu` device and surface, render thread, render graph, texture pool, GPU memory budgets, PBR renderer, shaders and dev hot-reload, overlay host, GPU timestamps, capture readback | `world`, `egui`, `winit`, `mcp` |
| `crates/profiler` | Thread-local CPU scopes, `GpuMarker` and `GpuTimes`, 2,000-frame history, `hierarchy` rollup, `Summary` statistics, OS RAM | `wgpu`, `egui`, `winit`, `mcp` |
| `crates/mcp` | HTTP server (`rmcp`, `axum`, `hyper`), request security, request queue, concurrency and timeout limits, typed tool schemas | `world`, `render`, `wgpu`, `winit`, `egui` |

## Dependencies between crates

- `apps/viewer` depends on `world`, `render`, `profiler` and `mcp`.
- `render` depends on `profiler`.
- `world`, `render` and `mcp` don't depend on each other.

`apps/viewer` does the translating. `apps/viewer/src/scene.rs` turns the `world::World` into `render::SceneData`, and `apps/viewer/src/mcp_bridge/` turns each `mcp::Request` into viewer, render or profiler actions.

## Conventions

| Topic | Convention |
| --- | --- |
| Coordinates | Right-handed, Y-up, meters, forward is `-Z` |
| Depth | Infinite reversed-Z: `Depth32Float`, clear to `0.0`, compare `GreaterEqual`, near plane `Camera::NEAR = 0.05` m |
| Scene color | Linear HDR `Rgba16Float` with physical exposure (`EV100`). The sun is in lux; ambient and background are in cd/m² |
| Display | Tone-mapped to `Rgba8Unorm` with AgX or Khronos PBR Neutral |

## Build modes

| | Debug (`cfg(debug_assertions)`) | Release |
| --- | --- | --- |
| WGSL | Loaded from disk and hot-reloaded | Embedded with `include_str!` |
| MCP | Starts on `127.0.0.1:47100/mcp` | Starts only with `--mcp` |
| `--headless` | Hides the window and renders off-screen on demand | Ignored |

## Other docs

- [data-flow.md](data-flow.md): threads, the frame handoff between main and render, off-screen mode, device-loss recovery and shutdown.
- [rendering.md](rendering.md): render passes, render graph, texture pool, GPU memory budgets, shaders, overlays and capture readback.
- [profiling.md](profiling.md): CPU and GPU timing, memory sampling, history, summaries, the profiler window and benchmark mode.
- [mcp.md](mcp.md): the MCP server, its security limits, tools, errors and the capture store.
