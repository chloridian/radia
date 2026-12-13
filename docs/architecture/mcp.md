`crates/mcp` lets local development agents drive the viewer over Streamable HTTP. Agents can read state, move the camera, change settings, capture images, read raw pixels, compare renders, test GPU recovery and run benchmarks. This doc covers the server, its security limits, the tools, their errors and the capture store.

## Server

The endpoint is `http://127.0.0.1:47100/mcp`, served on the `mcp` thread. Debug builds start it automatically. Release builds start it only with `--mcp`. If port 47100 is taken, the viewer runs without MCP and shows the reason in the side panel.

The server is stateless. It uses `NeverSessionManager` with `legacy_session_mode(false)`. When a client disconnects, the request's `CancellationToken` is canceled.

For off-screen checks, run a debug build with `cargo run -- --headless`. It keeps the window hidden, renders only when a tool needs a frame, and serves MCP on the same port.

## Security

The server only accepts requests that look like a local agent's.

- On Windows it binds with `SO_EXCLUSIVEADDRUSE`, so another local process can't take port 47100 with `SO_REUSEADDR`.
- It serves only the exact `/mcp` route.
- It rejects absolute-form URIs, missing or duplicate `Host` headers, userinfo in `Host`, and any `Host` other than `127.0.0.1:47100` or `localhost:47100`.
- It rejects every request with an `Origin` header, using `enforce_origin_validation()` with an empty allowlist. Browsers send `Origin` on cross-origin requests, so web pages can't call the server.
- `SafeFields` in `apps/viewer/src/logs.rs` escapes control characters and caps each logged field at 512 bytes and each message at 2,048 bytes. Untrusted tool names and shader errors never reach the log raw.
- `open_scene` accepts a `.scn` path only inside the open project. A path outside it, or any path with no project open, is refused. Untrusted-file limits still apply to the `.scn`, glTF, buffer and PNG files it reads, and responses never include file contents — only scene name, path and errors naming the file without quoting it.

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
| `WAIT_LIMIT` | 60 s for `capture`, `compare_captures` and `open_scene` with `wait: true` | `timed_out` |

## Tools

| Tool | What it does |
| --- | --- |
| `get_state` | Frame ID, build type, open scene and loading status, time of day, camera, console variables, render size (`null` follows the window), per-scene saved views, capabilities, draw error, device generation and recovery, recording and benchmark status. Debug builds can also run a shader check |
| `get_change` | Status of one of the last 256 changes: `waiting`, `applied` with its `FrameId`, `failed`, `not_applied` or `unknown` |
| `set_camera` | Jumps to a named saved view from `get_state` (applying its field of view if set) or a validated position and forward vector. Returns a `ChangeId` and the first `FrameId` that shows it |
| `get_cvars` | Lists console variables with value, kind (`bool`, `int`, `float`, `enumeration`, `vec2`, `vec3`, `vec4` or `color`), range or variant `names`, help and source layer (`default`, `scalability`, `scene`, `user` or `session`), filtered by an optional name prefix |
| `set_cvars`, `reset_cvars` | Sets console variables on the Session layer as one validated batch, or clears Session (and User with `user: true`). Returns a `ChangeId` |
| `set_render_size` | Renders at a fixed `width` and `height` (both or neither, each 256 to 4096) or follows the window when both are omitted; `r.render_scale` still applies. Returns a `ChangeId` |
| `set_time_of_day` | Sets the scene's time-of-day clock `hours` (0 to 24) and/or `scale` in game-minutes per real second (-1440 to 1440; 0 pauses), initializing default tilt (`23.4°`) when the scene has none. Returns a `ChangeId` |
| `set_time_frozen` | Freezes (`frozen: true`) or unfreezes (`frozen: false`) simulation time (cloud wind and time-of-day progression) for deterministic captures without clobbering the scene clock. Returns a `ChangeId` |
| `list_scenes` | Lists the open project's scene names and paths (1 to 100 per page) |
| `open_scene` | Opens a scene by project `name` (including `"test"`) or `.scn` `path` inside the project. Pass `wait: true` to wait for loading to finish within `WAIT_LIMIT` |
| `list_objects` | Lists objects with their transforms, mesh keys and material keys, 1 to 100 per page |
| `list_resources` | Current graph textures, passes, active pipelines, GPU memory per category (including geometry and textures) and VRAM |
| `get_logs` | Entries after a cursor at or above a level, from the 2,000-entry, 1 MiB log ring buffer |
| `get_profile` | Summary over 1 to 2,000 frames, plus up to 100 recent frames |
| `start_recording`, `stop_recording` | Turns profiler recording on or off |
| `capture` | Saves the final image, a one-frame debug view, or a named graph texture as PNG plus JSON metadata (`scene_loading` reports mid-load captures). Waits for scene loading by default (`wait_for_loading: false` skips the wait). Takes `after_frame`, `channel` and `range`. Debug builds also take `check_shaders` and `allow_stale_shaders` |
| `read_pixels` | Reads the raw values at 1 to 256 coordinates of a saved capture. Non-finite floats come back as `"NaN"`, `"Infinity"` or `"-Infinity"` |
| `compare_captures` | Compares two saved captures of the same size and format: `mae`, `rmse`, `max_abs_error`, `different_pixels` and an amplified difference PNG |
| `start_benchmark`, `get_benchmark`, `cancel_benchmark` | Runs, polls or cancels the 1080p benchmark through the open scene's saved views (requires at least two views and refuses while loading). See [profiling.md](profiling.md) |
| `simulate_device_loss` | Destroys the GPU device to test recovery |
| `quit` | Replies, then starts shutdown |

## Errors

Every tool failure is a `ToolError`. Its message starts with a stable code.

| Code | Meaning |
| --- | --- |
| `busy` | Too many calls or queued requests |
| `timed_out` | The viewer didn't answer within the tool's limit |
| `closed` | The viewer is shutting down |
| `invalid_arguments` | The arguments failed validation |
| `invalid_scene` | The `.scn` file or project couldn't be read or failed validation |
| `scene_loading` | The operation can't start while a scene is still loading |
| `superseded` | A newer `open_scene` request replaced this one before it finished |
| `window_hidden` | The capture's target frame can't be reached while the window is hidden |
| `benchmark_running` | A benchmark is running. `open_scene`, `capture`, `start_recording`, `stop_recording`, `set_camera`, `set_cvars`, `reset_cvars`, `set_render_size`, `set_time_of_day`, `set_time_frozen`, `set_environment` and `start_benchmark` return it |
| `no_working_shaders` | No shader has compiled yet |
| `shader_error` | The current shaders don't compile |
| `device_lost` | The GPU device was lost |
| `not_found` | No saved capture or scene matches the requested ID or name |
| `too_large` | The capture or comparison would exceed a size limit |
| `out_of_memory` | A memory budget is full |
| `capture_failed` | The capture failed for another reason |

## Capture store

`Captures` in `apps/viewer/src/captures.rs` keeps saved captures in RAM.

- It keeps up to `MAX_CAPTURES = 8` captures. `CaptureId`s only increase and are never reused.
- `MAX_CAPTURE_RAM = 256 MiB` covers raw pixels, encoded PNGs, difference images and work in progress. Each job reserves its worst case before it starts. To make room, the store evicts the oldest capture that no comparison is using.
- The `capture` thread encodes PNGs. A PNG over 16 MiB fails with a suggestion to capture at a smaller size with `set_render_size`.
