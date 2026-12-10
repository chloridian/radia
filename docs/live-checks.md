A live check runs the engine and proves a change through MCP: capture images, compare them, read raw values and measure. Use it for anything tests shouldn't cover, such as visuals, GPU behavior, shaders and performance. [architecture/mcp.md](architecture/mcp.md) lists every tool, limit and error code.

## Start the engine

| Command | Use it for |
| --- | --- |
| `cargo run -- --headless` | Most checks. The window stays hidden and the engine renders only when a tool needs a frame |
| `cargo run` | Checks that need a visible window: resizing, minimizing, input, the F12 profiler window |
| `cargo run --release -- --mcp` | Performance. Release builds serve MCP only with `--mcp` |

The viewer opens the most recent project, or the built-in test scene when there is none. Pass `-p <project folder or .proj file>` to check against a specific project, such as `cargo run -- --headless -p C:\Dev\.projects\sponza`.

Each one serves MCP on `http://127.0.0.1:47100/mcp`. Only one running instance can hold the port. A second one runs without MCP and shows why in its side panel, so close any other instance first.

Call `get_state` before anything else. It returns the frame ID, camera, settings, saved views, GPU capabilities, device status and any draw error. A draw error means the frame is broken before you've changed anything.

## Check a visual change

1. Before the change, call `set_camera` with a saved view: `overview`, `materials`, `thin_edges` or `toward_light`. Saved views make captures repeatable.
2. Call `capture` and note the returned capture ID.
3. Make the change. A Slang edit reloads on its own in debug builds. A Rust change needs a restart, and saved captures live in RAM, so they don't survive it. For a Rust change, note the first capture's PNG and `read_pixels` values at the points that matter, and compare those after the restart.
4. Call `set_camera` with the same view, then `capture` again.
5. Call `compare_captures` with both IDs. It returns `mae`, `rmse`, `max_abs_error`, `different_pixels` and a difference PNG. Raise `gain` to make small differences visible.
6. Look at both PNGs yourself. The metrics say how much changed, not whether the result is right.

Two captures of the same view with no change between them must match exactly. If they don't, the renderer has nondeterminism to fix before anything else.

After `set_camera`, `set_cvars` or `reset_cvars`, pass the returned frame ID to `capture` as `after_frame`. Otherwise the capture can show a frame from before the change. `get_change` reports whether a change applied, failed or wasn't applied.

## Look inside a frame

- `capture` with `view_mode` renders one frame in another view without changing settings: `lit`, `base_color`, `world_normal`, `roughness`, `metallic`, `depth`, `luminance`, `wireframe`, `shadow_cascades`, `contact_shadows` or `ao`.
- `capture` with `{"texture": "<name>"}` saves an intermediate graph texture. `list_resources` lists the texture names, passes, pipelines and GPU memory.
- `channel` shows one of `r`, `g`, `b` or `a`. `range` maps a `[min, max]` value range to the PNG's 0 to 1, which makes HDR values and depth readable.
- `read_pixels` reads raw values at up to 256 `[x, y]` coordinates, with the origin at the top left. Use it to check a value exactly, or to find NaN and infinity, which come back as `"NaN"`, `"Infinity"` and `"-Infinity"`.

## Check a shader edit

In a debug build, `Reloader` picks up a saved Slang file within about half a second and recompiles only the programs that import it. Compiling takes 0.4 to 0.9 s and rebuilding the pipelines about 0.9 s more, so an edit shows up 2 to 3 s after saving.

1. Save the edit and call `get_state` with `check_shaders: true`. That checks the files immediately, so `draw_error` reflects the edit.
2. If the shader has an error, `capture` returns `shader_error` with the file, line and column, instead of an old image. Pass `allow_stale_shaders: true` to capture with the last working shaders anyway.
3. Fix the error and capture again. The view must update without a restart.

Release builds embed the shaders `build.rs` compiled, so an edit there changes nothing until you rebuild.

## Check robustness

- Call `simulate_device_loss`, then `get_state` until the device generation has increased. Capture the same view as before and compare: the scene, fonts, camera and saved captures must survive.
- Hide or minimize the window during a `cargo run` session and call `capture`. It must still return a frame.
- `get_logs` with `min_level: "warn"` returns warnings and errors after a cursor. Read it after every check, since a frame can look right while the log fills with errors.
- For GPU validation, set `WGPU_VALIDATION=1` and confirm in the log that the Vulkan validation layer loaded. Without the layer, a clean log proves nothing. If the Vulkan SDK isn't installed, ask the project owner before installing it, or report the check as not run.

## Profile a change

Profile in a release build (`cargo run --release -- --mcp`) with no builds, tests or other GPU work running. Debug timings are only good for comparing with other debug timings.

1. Call `start_recording`. The profiler records nothing until you do.
2. Put the engine in the state you want to measure: a saved view, a setting, a shader reload or a resize.
3. Call `get_profile`. `frames` sets how many of the newest frames to summarize, up to 2,000. `recent` lists up to 100 frames one by one, which shows a spike that an average hides.
4. Call `stop_recording`.

`get_profile` returns:

| Field | Shows |
| --- | --- |
| `frame_time`, `over_16_7_ms`, `spikes` | Whether the frame budget holds. A spike is a frame over twice the median of the previous 120 |
| `main_thread`, `render_thread`, `gpu` | Which side is the bottleneck. CPU wait time isn't counted as work |
| `gpu_passes` | Mean GPU time per render pass, by name and category |
| `input_delay` | Time from main applying input to the present of the frame that shows it |
| `gpu_missing`, `dropped_timings` | Gaps in the data. Both should be 0 or close to it; if not, the profile is incomplete |
| `ram_bytes`, `vram` | Process RAM, and VRAM from the engine's budgets, `wgpu`'s allocator and the OS |

To check a change to the profiler itself:

- A new GPU pass must appear in `gpu_passes` with the right category, and `gpu_missing` must stay near 0.
- `get_profile` doesn't return CPU scopes. A new `profiler::scope!` shows up only in the F12 window's Timeline and Hierarchy views, so start `cargo run`, open F12 and look, or list it for the project owner to check.
- Recording on and off must not change frame time by more than noise. Compare two `get_profile` runs, or two benchmarks.

## Measure with the benchmark

The benchmark is the number to compare between commits.

1. Start `cargo run --release -- --mcp` with nothing else running.
2. Call `start_benchmark`. It renders 300 warmup frames and 1,800 measured frames at 1920x1080 along the same path through the saved views every run.
3. Poll `get_benchmark` until its status is finished. The report has frame time, spikes, thread and GPU times, GPU passes and memory, plus the adapter, backend and driver.
4. Run the same benchmark on `main`, built and run the same way, and compare.
5. Record the commit, CPU, GPU, driver, Windows version, settings and both results in the PR description.

While a benchmark runs, tools that would disturb it return `benchmark_running`. `cancel_benchmark` stops it and restores the camera, settings and panels.

## When captures aren't enough

Use RenderDoc to see draw calls, pipeline state and resource contents for a single frame. If your agent has a RenderDoc MCP server, it can capture and inspect the frame itself.

## What only the project owner can check

How the camera feels, how input responds and whether the interface reads well need a person. List these in your report under what the project owner should try. The controls are WASD and Q/E to move, F1 to show or hide the panels, F12 for the profiler window and Esc to cancel a benchmark.
