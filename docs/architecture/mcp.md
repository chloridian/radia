`crates/mcp` lets local development agents drive Radia over Streamable HTTP. Agents can read state, move the camera, change settings, capture images, read raw pixels, compare renders, test GPU recovery and run benchmarks. This doc covers the server, its security limits, the tools, their errors and the capture store.

## Server

The endpoint is `http://127.0.0.1:47100/mcp`, served on the `mcp` thread. Debug builds start it automatically. Release builds start it only with `--mcp`. If port 47100 is taken, Radia runs without MCP and shows the reason in the side panel.

The server is stateless. It uses `NeverSessionManager` with `legacy_session_mode(false)`. When a client disconnects, the request's `CancellationToken` is canceled.

For off-screen checks, run a debug build with `cargo run -- --headless`. It keeps the window hidden, renders only when a tool needs a frame, and serves MCP on the same port.

## Security

The server only accepts requests that look like a local agent's.

- On Windows it binds with `SO_EXCLUSIVEADDRUSE`, so another local process can't take port 47100 with `SO_REUSEADDR`.
- It serves only the exact `/mcp` route.
- It rejects absolute-form URIs, missing or duplicate `Host` headers, userinfo in `Host`, and any `Host` other than `127.0.0.1:47100` or `localhost:47100`.
- It rejects every request with an `Origin` header, using `enforce_origin_validation()` with an empty allowlist. Browsers send `Origin` on cross-origin requests, so web pages can't call the server.
- `SafeFields` in `apps/viewer/src/logs.rs` escapes control characters and caps each logged field at 512 bytes and each message at 2,048 bytes. Untrusted tool names and shader errors never reach the log raw.

## Limits

| Limit | Value | When it's hit |
| --- | --- | --- |
| `MAX_CONNECTIONS` | 32 TCP connections | The server stops accepting until one closes |
| `HEADER_READ_TIMEOUT` | 5 s | `hyper` drops the connection |
| `BODY_READ_TIMEOUT` | 5 s | `408 Request Timeout` |
| `MAX_REQUEST_BYTES` | 64 KiB | `413 Payload Too Large` |
| `CALLS_AT_ONCE` | 8 tool calls | `busy` |
| `QUEUE_LIMIT` | 32 requests waiting for the main thread, which takes at most 32 per wake | `busy` |
| `DEFAULT_LIMIT` | 10 s per tool call | `timed_out` |
| `WAIT_LIMIT` | 60 s for `capture` and `compare_captures` | `timed_out` |

## Tools

| Tool | What it does |
| --- | --- |
| `get_state` | Frame ID, build type, camera, settings, saved views, capabilities, draw error, device generation and recovery, recording and benchmark status. Debug builds can also run a shader check |
| `get_change` | Status of one of the last 256 changes: `waiting`, `applied` with its `FrameId`, `failed`, `not_applied` or `unknown` |
| `set_camera` | Jumps to a saved view or a validated position and forward vector. Returns a `ChangeId` and the first `FrameId` that shows it |
| `set_settings`, `reset_settings` | Applies a validated settings patch all at once, or restores the defaults |
| `list_objects` | Lists objects with their transforms, mesh keys and material keys, 1 to 100 per page |
| `list_resources` | Current graph textures, passes, active pipelines, GPU memory per category and VRAM |
| `get_logs` | Entries after a cursor at or above a level, from the 2,000-entry, 1 MiB log ring buffer |
| `get_profile` | Summary over 1 to 2,000 frames, plus up to 100 recent frames |
| `start_recording`, `stop_recording` | Turns profiler recording on or off |
| `capture` | Saves the final image, a one-frame debug view, or a named graph texture as PNG plus JSON metadata. Takes `after_frame`, `channel` and `range`. Debug builds also take `check_shaders` and `allow_stale_shaders` |
| `read_pixels` | Reads the raw values at 1 to 256 coordinates of a saved capture. Non-finite floats come back as `"NaN"`, `"Infinity"` or `"-Infinity"` |
| `compare_captures` | Compares two saved captures of the same size and format: `mae`, `rmse`, `max_abs_error`, `different_pixels` and an amplified difference PNG |
| `start_benchmark`, `get_benchmark`, `cancel_benchmark` | Runs, polls or cancels the 1080p benchmark. See [profiling.md](profiling.md) |
| `simulate_device_loss` | Destroys the GPU device to test recovery |
| `quit` | Replies, then starts shutdown |

## Errors

Every tool failure is a `ToolError`. Its message starts with a stable code.

| Code | Meaning |
| --- | --- |
| `busy` | Too many calls or queued requests |
| `timed_out` | Radia didn't answer within the tool's limit |
| `closed` | Radia is shutting down |
| `invalid_arguments` | The arguments failed validation |
| `window_hidden` | The capture's target frame can't be reached while the window is hidden |
| `benchmark_running` | A benchmark is running. `capture`, `start_recording`, `stop_recording`, `set_camera`, `set_settings`, `reset_settings` and `start_benchmark` return it |
| `no_working_shaders` | No shader has compiled yet |
| `shader_error` | The current shaders don't compile |
| `device_lost` | The GPU device was lost |
| `not_found` | No saved capture has that ID |
| `too_large` | The capture or comparison would exceed a size limit |
| `out_of_memory` | A memory budget is full |
| `capture_failed` | The capture failed for another reason |

## Capture store

`Captures` in `apps/viewer/src/captures.rs` keeps saved captures in RAM.

- It keeps up to `MAX_CAPTURES = 8` captures. `CaptureId`s only increase and are never reused.
- `MAX_CAPTURE_RAM = 256 MiB` covers raw pixels, encoded PNGs, difference images and work in progress. Each job reserves its worst case before it starts. To make room, the store evicts the oldest capture that no comparison is using.
- The `capture` thread encodes PNGs. A PNG over 16 MiB fails with a suggestion to lower the render size.
