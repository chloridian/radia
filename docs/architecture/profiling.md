`crates/profiler` records CPU spans per thread without locks, collects GPU pass timings, keeps a 2,000-frame history and computes summaries. The F12 profiler window, the MCP `get_profile` tool and `BenchmarkReport` all read the same data. This doc covers CPU timing, GPU timestamps, memory sampling, history and summaries, the profiler window and benchmark mode.

## CPU timing

Each profiled thread has a thread-local `CpuTimer` with a fixed buffer of `MAX_SPANS = 256` spans per frame. Spans past the limit are counted as dropped, with no allocation.

`profiler::scope!("Name")` pushes a nested RAII guard. It skips `Instant::now()` when profiling is off, and closes on early return or panic.

Worker threads flush each finished top-level scope to a shared queue. `Profiler::frame_done` splits a worker span across every frame it overlaps.

A span is either `SpanKind::Work(Category)` or `SpanKind::Wait`. Keeping waits separate lets graphs and summaries tell CPU work apart from idle, vsync and acquire time.

## GPU timestamps

`GpuTimer` uses `wgpu::Features::TIMESTAMP_QUERY` directly, with no external profiler crate. It times every graph pass plus the two overlay passes.

`GpuTimer` has 4 readback slots and never stalls rendering. Each frame's `GpuFrame` is one of:

| `GpuFrame` | Meaning |
| --- | --- |
| `Measured(GpuTimes)` | Timestamps arrived |
| `Pending` | Timestamps haven't arrived yet |
| `Missing` | All slots were busy, so this frame has no timing. It never shows as 0 ms |
| `Unavailable` | The device doesn't support timestamp queries |

Every graph pass and overlay pass has a `GpuMarker`: a name and a `GpuCategory` (`Opaque`, `Transparent`, `ShadowsAndDepth`, `GlobalIllumination`, `PostProcessing`, `Ui` or `Others`).

Results arrive one or two frames after submission. They're matched to their `FrameRecord` by `RenderFrame`, even after recording stops. Timestamps that go backward are rejected.

## Memory sampling

RAM is sampled from the OS periodically: `K32GetProcessMemoryInfo` on Windows and `/proc/self/status` on Linux.

`Vram` combines three sources:

| Field | Source |
| --- | --- |
| `estimated` | Radia's `GpuMemory` reservations |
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
