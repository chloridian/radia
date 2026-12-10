Each piece of authoritative mutable state has one owning thread. Threads talk through bounded channels, immutable snapshots and `WakeMain` callbacks, never broad locks. This doc covers the threads, the frame handoff between main and render, off-screen mode, device-loss recovery and shutdown.

## Threads

| Thread name | Crate | Owns |
| --- | --- | --- |
| main | `apps/viewer` | Event loop, window and surface creation, input, camera navigation, `World`, `Settings`, profiler history, `Captures`, `Benchmark`, egui layout, MCP request dispatch |
| `render` | `crates/render` | `wgpu` device, queue and surface, `Renderer`, render graph, `TexturePool`, `GpuMemory`, `OverlayHost`, `GpuTimer`, capture readback, device recovery |
| `mcp` | `crates/mcp` | Single-threaded Tokio runtime, HTTP/1 accept loop, request security, `rmcp` tool handlers, bounded request queue |
| `capture` | `apps/viewer` | PNG encoding (16 MiB cap) and `compare_captures` metrics and difference PNGs |
| `Shader Reload` (debug only) | `crates/render` | Polls Slang files, compiles shaders and pipelines off the render thread |
| `fatal error` (Windows only) | `apps/viewer` | Shows the fatal error message box. Other platforms print to stderr |

The `render`, `mcp`, `capture` and `Shader Reload` threads each hold an `ExitGuard`. It records why the thread stopped and calls `WakeMain` even on panic, because a closed channel alone can't wake `winit`.

`WakeMain` sends `AppEvent::Render` through the `winit` event loop proxy. An `AtomicBool` coalesces wakeups, so a burst of MCP or worker messages sends one event.

## Frame handoff

Main keeps at most one frame in flight on the CPU (`FrameClock`). The render thread keeps up to two GPU submissions in flight (`InFlight`). The channels are bounded: `TO_RENDER_CAPACITY = 8` and `FROM_RENDER_CAPACITY = 16`.

One frame goes through these steps:

1. Main sends `ToRender::Begin` with the frame ID, device generation, size, vsync and output target.
2. Render waits for a free in-flight slot, then acquires the swapchain texture or the off-screen texture.
3. Render answers `FromRender::Ready`, which is either ready to draw or `NotReady` with a reason.
4. If the frame is drawable, main applies input, MCP changes, egui and the profiler window, then sends `ToRender::Frame` with the camera, settings, optional scene, overlay and optional capture. Render plans the graph, encodes the passes, overlay and capture copy, submits, presents and answers `FromRender::FrameDone`.
5. Otherwise main sends `ToRender::Skip`.

Every `FromRender::Ready` gets exactly one `ToRender::Frame` or `ToRender::Skip`.

`NotReady` reasons are `OldGeneration`, `DeviceLost`, `NoSurface`, `Timeout`, `Outdated`, `Occluded`, `SurfaceError` and `OffScreenFailed`.

## Messages

| `ToRender` | Purpose |
| --- | --- |
| `Begin`, `Frame`, `Skip` | Frame handoff |
| `Surface` | Main's reply to `FromRender::SurfaceRequest` during recovery |
| `SimulateDeviceLoss` | Destroys the device to test recovery |
| `SetShaderReloadPaused` (debug only) | Pauses Slang polling during a benchmark |
| `CheckShaders` (debug only) | Runs a shader check now |

| `FromRender` | Purpose |
| --- | --- |
| `Ready`, `FrameDone` | Frame handoff. `FrameDone` carries the outcome, resources, profile and present mode |
| `CaptureDone` | A capture readback finished |
| `SurfaceRequest` | Render needs a new surface during recovery |
| `ShaderCheck` (debug only) | Result of a shader check |
| `DeviceReady` | A device is ready, with its generation, adapter and capabilities |
| `DeviceRecovering` | The device was lost and recovery started |
| `DeviceLost` | Recovery failed for good |

## Off-screen and headless mode

The viewer renders off-screen when the window is minimized after its first show, or when a debug build starts with `--headless`.

- Continuous rendering stops. `Viewer::wake_at()` returns `None` when idle.
- `Viewer::needs_off_screen_frame()` asks for one `Output::OffScreen` frame only when there's work: the first scene upload after `DeviceReady`, a pending MCP camera or settings change, or a capture.
- Off-screen frames render into a `COPY_SRC | RENDER_ATTACHMENT` texture at the last valid window size, `1280x720` by default.
- While a capture readback or debug shader check is running, `RenderLoop` polls with a 5 ms `recv_timeout`, so `FromRender::CaptureDone` and `FromRender::ShaderCheck` arrive without another frame.

## Device-loss recovery

The render thread is in one of these states:

- Active: rendering normally.
- Recovering: entered from Active on a lost device or `SimulateDeviceLoss`. It returns to Active once a new surface and device are ready.
- Fatal: three failures within 60 seconds, reported as `FromRender::DeviceLost`.
- Closed: shutdown, from Active or Recovering.

Recovery goes through these steps:

1. Render stops submitting work. It cancels any capture readback with `CaptureError::DeviceLost` and any shader check, then drops `GpuTimer`, the off-screen target, the profiler window surface, `Renderer` (which stops `Reloader`), the GPU state of `OverlayHost`, `WindowSurface` and `Gpu`. `OverlayHost` keeps its CPU `TextureCopies`.
2. `RecoveryBudget` records a timestamp for each device loss and each failed recovery attempt. The third within 60 seconds is fatal.
3. Render asks main for a new surface with `FromRender::SurfaceRequest`, without blocking either thread. While it waits, it ignores `Frame` and `Skip` messages from the old generation but still records egui texture changes and honors shutdown.
4. Render increments `DeviceGeneration`, builds a new `Gpu`, `WindowSurface` and `Renderer`, and sends `FromRender::DeviceReady`. Debug builds reuse the last working shader `Sources`. Main sends `SceneData` again, unless the last upload failed, and reopens the profiler window surface if it was open. Saved captures survive.

## Shutdown

A window close or the MCP `quit` tool calls `Viewer::close` with a 3 s deadline (`CLOSE_LIMIT` in `app.rs`). The render and capture steps share what remains of it.

1. A pending device-loss request and debug shader checks fail with `ToolError::Closed`, and pending captures are canceled.
2. `McpBridge::close()` stops the MCP server, with its own 1 s limit.
3. `RenderThread::close()` sets the closing flag, drops the sender and waits for GPU teardown and the surface drop while the window still exists. It waits at most 2 s (`RENDER_CLOSE_LIMIT`), or less if the deadline is closer.
4. `ProfilerWindow::clear_retiring()` drops retired `Arc<Window>` handles on the main thread.
5. `Captures::close()` stops the capture worker with whatever time is left.

If the render thread or the capture worker doesn't stop in time, the viewer logs an error and calls `process::exit(1)`.
