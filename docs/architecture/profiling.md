`crates/profiler` records CPU spans per thread without locks, collects GPU pass timings, keeps a 2,000-frame history and computes summaries. The F12 profiler window, the MCP `get_profile` tool and `BenchmarkReport` all read the same data. This doc covers CPU timing, GPU timestamps, memory sampling, history and summaries, the profiler window and benchmark mode.

CPU and GPU timing are always on. There's no switch in the toolbar, settings or frame messages, so every frame in the history has complete data. Record only pauses adding frames to the history.

## CPU timing

The instrumentation API is three macros:

| Macro | Use |
| --- | --- |
| `profiler::scope!("Name")` or `scope!("Name", ui)` | Work. Ends when the enclosing block ends, including on `return`, `?` and panics. |
| `profiler::wait!("Name")` | Time the thread is blocked on the GPU, the surface or another thread |
| `profiler::span!("Name", start, end)` | A wait with known times that happened outside the engine's code, such as winit's idle time. Only at depth 0. Its start is clamped to the thread's last `end_frame`. |

Each macro makes a `static Marker` and a guard bound to a hidden local. The optional category is lowercase (`rendering`, `scripts`, `streaming`, `networking`, `ui`, `others`), so a misspelled one doesn't compile. A scope without one takes its parent's, and a top-level scope without one is `Others`. Waits have no category and are drawn as one muted band. A span's resolved kind is `SpanKind::Work(Category)` or `SpanKind::Wait`.

Each thread keeps a thread-local buffer of up to `MAX_SPANS = 256` spans per frame, with no locks or atomics per scope. A span is pushed when its scope opens, so parents always come before their children and depth comes from the open-scope stack. Once the buffer is full, every scope that opens is dropped and counted, without allocating, so a dropped scope's children are dropped too.

The main and render threads call `profiler::frame_thread()` at startup and `profiler::end_frame()` once per frame, only at depth 0. A frame is everything between two `end_frame` calls. Skipped frames still call `end_frame` and drop the result. The main thread ends its frame in `ready` just before sending `Frame`. The render thread ends it in `finish`, after `RenderLoop`, `Surface.Present` and `ProfilerWindow.Present` have closed.

Other threads are workers. Each finished top-level scope, up to 256 spans, goes to the recorder through a 64-message channel. Spans wait up to 2 s for the frames they overlap, and each frame's timeline shows the part that overlaps it. Anything dropped is counted. The hierarchy shows only the main and render threads.

### Names

Names use `Type.Method` in `PascalCase` for the engine's own types, with acronyms in capitals (`UI.Run`, `MCPBridge.Answer`). Top-level loops (`ViewerLoop`, `EditorLoop`, `RenderLoop`) and idle time named `WaitFor<what>` are the only names that aren't a method. A blocking call keeps its method name, such as `Surface.Present`. Waits always get a scope. Work gets one only when it's a large, separate block that can take a measurable share of the frame; a parent with large self time is the signal to add one inside it. Worker threads are named with `thread::Builder::name`, which becomes their row.

## GPU timestamps

`GpuTimer` uses `wgpu::Features::TIMESTAMP_QUERY` directly, with no external profiler crate. It times every graph pass plus the two overlay passes.

`GpuTimer` has 4 readback slots and never stalls rendering. Each frame's `GpuFrame` is one of:

| `GpuFrame` | Meaning |
| --- | --- |
| `Measured(GpuTimes)` | Timestamps arrived |
| `Pending` | Timestamps haven't arrived yet |
| `Missing` | All slots were busy, so this frame has no timing. It never shows as 0 ms |
| `Unavailable` | The device doesn't support timestamp queries |

Every graph pass and overlay pass has a `GpuMarker`, built inline with `profiler::marker!("Name", category)`. The category is required and is one of `opaque`, `transparent`, `shadows_and_depth`, `global_illumination`, `post_processing`, `ui` or `others`. The UI reads the category from the pass, never its name. Pass names are also the `wgpu` labels RenderDoc shows.

`graph.group("Name", |graph| ..)` nests passes and wraps them in encoder debug groups. A group's time runs from its first pass's start to its last pass's end. `GpuTimes` stays a flat list in recording order with a `depth` per entry. Charts stack only passes, never groups. The scene graph records under the `ViewerLoop` group, and the overlay and profiler window record at the top level, so the scene's total excludes the tools.

### Rendering counters

Graph passes draw through `PassEncoder`, a thin wrapper over `wgpu::RenderPass` that counts as it forwards, so no draw goes uncounted. Each pass carries `PassStats`: draw calls, batches, pipeline switches, triangles and vertices. Pipelines are `Pipeline { pipeline, topology }`, because `wgpu` can't read topology back. A batch is a run of draws with no state change between them. egui needs a raw `RenderPass<'static>`, so the overlay counts from its primitives instead: one indexed draw per mesh with a non-empty clip rectangle.

Results arrive one or two frames after submission. They're matched to their `FrameRecord` by `RenderFrame`, even after recording stops. Timestamps that go backward are rejected.

## Memory sampling

RAM is sampled from the OS twice a second: `K32GetProcessMemoryInfo` on Windows and `/proc/self/status` on Linux. macOS shows "unavailable". The OS and allocator VRAM numbers are also sampled twice a second. The engine's own estimates are read every frame. There's no allocator hook or per-allocation tracking.

`Vram` combines three sources:

| Field | Source |
| --- | --- |
| `estimated` | The engine's `GpuMemory` reservations |
| `allocator` | `wgpu`'s allocator report, as `Allocated { allocated, reserved }` |
| `os` | The OS device-local usage and budget, as `OsBudget { usage, budget }`, read by `render::budget::device_local` |

## History and summaries

`History` keeps the last `HISTORY_FRAMES = 2,000` `FrameRecord`s. Records are keyed by two newtypes, `RecordedFrame` and `RenderFrame`, so the two counters can't be mixed up.

`Summary::of` computes:
- mean, nearest-rank `p50`, `p95` and `p99`, and max
- frames over 16.7 ms
- spikes, meaning frames over twice the median of the previous 120 frames
- missing GPU frames and dropped spans
- mean GPU time per pass

## Profiler window

F12 opens a separate borderless window owned by `ProfilerWindow`. The viewer redraws it at most every 33 ms (`REDRAW`) and only when something changed. The render thread presents it without vsync.

The graphs fit all 2,000 frames into the window width, with pixel columns aligned to frame numbers. `SeriesCache` updates the per-column data incrementally each frame. Selecting a frame pins its `FrameRecord`, even after it leaves the 2,000-frame history. The Current button switches back to following live frames.

The details pane has three views:

- Timeline: rows for the main thread, render thread and GPU, with nested bars, pan and zoom, double-click to fit, and tooltips.
- Hierarchy: a merged call tree with `Total %`, `Self %`, `Total ms`, `Self ms` and `Calls`, built from `profiler::hierarchy`.
- Summary: 2-second rolling averages refreshed twice a second, the probable frame-rate limiter (`Frame limit`, `VSync`, `GPU`, `Main thread` or `Render thread`), issues, top-level costs and memory.

## Benchmark mode

`apps/viewer/src/benchmark.rs` runs at `BENCHMARK_WIDTH` x `BENCHMARK_HEIGHT` (1920x1080) with panels hidden, vsync off and the frame limit off.

1. Debug builds run one shader check, with a 10 s limit, and pause shader polling until the benchmark ends.
2. It draws 300 warmup frames.
3. It measures 1,800 frames along a smoothstep path through the four saved views, `Overview`, `Materials`, `ThinEdges`, `TowardLight` and back to `Overview`. The frame index alone drives the path, so every run is the same.
4. It draws up to 4 more frames to collect trailing GPU timestamps.

On finish, cancel (`Esc` or `cancel_benchmark`) or failure (hidden or minimized window, or device loss), it restores `Navigation` (position, rotation, velocity), `Settings` and the profiler's recording state.

While a benchmark runs, camera input is ignored, and the MCP tools that would disturb it return `benchmark_running` (see [mcp.md](mcp.md#errors)).
