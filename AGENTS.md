This repository is Radia's game engine, written in Rust on `wgpu`. The end product it serves is an original, desktop-only social game where friends spend time together in small, beautiful, well-made places. Other projects may use the engine later. Build general engine features, such as assets, rendering and scenes, and judge each one by what that game will need. Second Life, IMVU, VRChat and s&box are sources of ideas; the game's own needs decide the design.

Rules start with a keyword. ALWAYS and NEVER have no exceptions. PREFER and AVOID are defaults; break one only for a reason you state in your report.

## Targets

- 60 fps at 1080p on an RTX 2060 with 6 GB, targeting the performance and scene complexity envelope of well-optimized games from roughly 2018 to 2020. This is a performance target, not a restriction on the visual style, rendering techniques or implementation technologies Radia may use.
- ALWAYS research recent papers, technical talks and open implementations before selecting a major rendering technique. Do not turn routine implementation choices into research exercises.
- ALWAYS compare major rendering alternatives by visual quality, measured cost on the RTX 2060, memory use, implementation complexity and hardware compatibility. Prefer quality per cost, not age or popularity.
- ALWAYS validate performance-sensitive rendering choices on the reference hardware before adopting them.

## Commands

- `just` lists every recipe.
- ALWAYS run `just fmt`, `just clippy` and `just test -p <crate>` after a code change. NEVER run `cargo fmt`; `rustfmt.toml` needs the nightly rustfmt that `just fmt` uses.
- NEVER assume a clippy warning or test failure was already there. Fix it or report it.
- `just test-gpu -p <crate>` runs the ignored GPU tests. `just bench -p <crate> -- <filter>` runs the Divan benchmarks.
- Run `just slang` once, and again after `crates/render/slang-version.txt` changes; builds need the pinned Slang.
- `cargo run` hot-reloads Slang and serves MCP on `127.0.0.1:47100/mcp`. `cargo run -- --headless` does the same off-screen. `cargo run --release` embeds the compiled shaders and serves MCP only with `--mcp`.
- ALWAYS read `docs/live-checks.md` before a live check, a profile or a benchmark.
- If a command is broken, report that check as not run and continue with work that doesn't depend on it.
- NEVER change the toolchain, `justfile`, CI, lint or formatting settings unless asked.

## Workflow

1. Find the concept that owns the change and extend the code that already does part of the job. If the structure gets in the way, fix the structure first.
2. Treat anything hard to reverse or that other systems depend on as an architectural change, including a new crate or Cargo dependency. Compare alternatives and write a spec in `plans/`: data and ownership, interfaces, lifecycle, limits, failures and reasons. NEVER code it before the project owner approves the spec.
3. Evaluate review feedback independently: fix real bugs, push back on speculative edge cases, and ALWAYS stop to ask the project owner if a change or review loop starts growing scope or touching unrelated subsystems.
4. Delete everything the change leaves unused. `just machete` finds unused dependencies.
5. Report what changed, each check's result, any check you skipped and why, what you checked live, and what the project owner should try. For a simple feature, describe the approach in a few lines. Explain substantial test additions when their purpose or complexity is not obvious. List every new `pub` item another crate can use, with its reason.
6. Call the feature "ready to try". NEVER call it done or finished; the project owner decides that after using it.

Git ignores `plans/`, so other worktrees don't have it. Put what a delegated task needs in its brief. Once a feature is built, move only lasting, non-obvious, actionable rules into this file ("traps to avoid, not maps to follow") and delete its spec. Give each rule or contract one authoritative home and link instead of duplicating it across docs.

## Architecture

- ALWAYS read the matching file in `docs/architecture/` before adding a dependency, moving work between crates, or changing threads, rendering, profiling, MCP or console variables: `overview.md` (crate ownership, allowed dependencies, conventions, build modes), `data-flow.md`, `rendering.md`, `profiling.md`, `mcp.md` or `cvars.md`.
- ALWAYS answer every `FromRender::Ready` with exactly one `ToRender::Frame` or `ToRender::Skip`.
- ALWAYS declare dependencies in the root `[workspace.dependencies]` and use them with `.workspace = true`. PREFER `default-features = false` with only the features in use. Run `just security` after adding one.

## Design

- ALWAYS read `docs/ui-design.md` before adding or changing UI views, components, chrome, layout, copy or interactions.
- ALWAYS design APIs and interfaces for clarity at the point of use over brevity. Make common cases work with sensible defaults and disclose advanced options progressively.
- ALWAYS keep APIs narrow and opinionated. Reject speculative traits, flags and configuration; design for concrete callers.
- PREFER making invalid states unrepresentable through types and validated constructors rather than runtime checks or conventions.
- ALWAYS give authoritative mutable state one owner. Share it between threads through immutable snapshots or messages. AVOID broad locks.
- ALWAYS validate a change and everything it depends on before applying it, so a failure leaves the state and its indexes consistent.
- ALWAYS give every CPU memory, GPU memory and disk resource one owner, a clear lifetime and a budget.
- ALWAYS size budgets, batches and worker counts from the machine's hardware, and use spare capacity when it makes Radia faster. Give each limit a measurable reason.
- NEVER run blocking or expensive work on the UI or render thread. Make long work cancelable.
- ALWAYS bound queues and work in progress, and define what happens when they're full.
- PREFER packed layouts for data that's used often or exists in large numbers, and measure the result. Keep other data simple.
- PREFER the smallest coherent design whose behavior and ownership are obvious at the point of use. NEVER introduce abstractions, layers, configuration or defensive machinery without a concrete need.
- NEVER preserve existing complexity when a simpler model is safe. Honor the developer's intended approach where it is sound instead of replacing it with a preferred architecture.

## Code

- ALWAYS read `docs/style-guide.md` before writing or refactoring Rust code, naming items, or changing an API.
- ALWAYS make code as clear as possible through precise names, types and straightforward structure before considering comments.
- ALWAYS finish a rename in the same change: every type, variant, trait, field, function, string, shader name, test and doc that names the concept. Search for the old name afterwards; it must have no hits.
- NEVER use comments to narrate code, restate what an expression does, or compensate for unclear names or control flow.
- PREFER no comment when the code already communicates its intent. Add one only when it preserves information the code cannot express clearly, such as a non-obvious reason, important invariant, limitation or workaround.
- ALWAYS document the safety invariants of every unsafe block with a concise // SAFETY: comment.
- PREFER doc comments for public APIs only when callers need contracts, invariants or usage requirements that cannot be understood from the signature and types.
- NEVER put stale-prone anchors (variant counts, line numbers, caller lists) or temporal references ("previously", "used to") in comments or docs; describe only the current invariant and let readers grep.
- ALWAYS give each file one responsibility and group files by concept. Split by responsibility, not length.
- PREFER putting code that sibling modules share in its own module or their parent's `mod.rs`. AVOID one sibling importing from another.
- ALWAYS order each file as inner attributes, module declarations, imports and re-exports, constants and statics, type aliases, types with their impls, free functions, then tests.
- ALWAYS put `use` at module scope, under the same `#[cfg(..)]` as the code that needs it.
- ALWAYS import clearly named types and traits directly, such as `HashMap`. For free functions and generic names, import the module and write `mem::take` or `io::Result`.
- NEVER write more than one module in a path outside `use`: `wgpu::Buffer`, not `std::time::Duration::from_secs`. NEVER use `super` more than once; use `crate::` for anything higher.
- PREFER the smallest visibility that works: private inside a module, `pub(crate)` inside a crate, `pub` only for cross-crate APIs.
- PREFER fixing the code over `#[expect]` on a lint. Clippy already rejects `#[allow]`.

## Errors and logging

- ALWAYS treat files, downloaded data, user content and MCP input as untrusted. Return an error for malformed or very large input, without crashing, stalling or unbounded memory use.
- NEVER use `unwrap`, `expect`, unchecked arithmetic, or indexing or slicing that can panic unless the code already guarantees they're safe. NEVER base that guarantee on untrusted input.
- ALWAYS define typed errors with `thiserror` in `crates/`. `anyhow` belongs only in `apps/viewer`.
- ALWAYS log each error once, where it's handled, and show users the failures that affect them.
- NEVER silently discard a fallible result with `let _ =`. Propagate with `?`, handle explicitly, or log it; if ignoring a failure is genuinely safe, comment why.
- ALWAYS count events or rate-limit logs in code that runs per frame or per object.

## Testing

- NEVER use automated visual or screenshot tests to judge subjective appearance, visual quality, camera feel or input feel; check those by running Radia.
- ALWAYS test deterministic behavior where a test can catch a real bug, including UI state transitions, input mapping, focus and navigation, selection, drag-and-drop behavior, and interaction logic.
- ALWAYS test likely bugs that are hard to notice while using Radia: untrusted input, permissions, concurrency, cancellation, state that must stay consistent, and recovery after failures.
- PREFER adding a stress test whenever a change introduces a budget, cap, queue, or scaling path that normal scenes don't exercise: use procedural scenes for live GPU/rendering stress and benchmarks, and targeted unit tests or Divan benchmarks for CPU, allocator, and concurrency stress so `just test` stays fast.
- ALWAYS make each test protect one behavior, at the lowest level that can catch it and at no other. AVOID testing private details.
- PREFER tables for cases that differ only in data. PREFER property-based tests where operations interact, such as reordering or ID reuse, with valid inputs and repeatable failures.
- NEVER wait a fixed time in a test; wait for a signal that work is done. Use a controlled clock for deadlines.
- ALWAYS name tests `<subject>_<outcome>`, such as `full_queue_rejects_upload`. Put them at the end of the file they cover, in a sibling `<name>_tests.rs` when they crowd the code, or in the module's `tests/` folder if it has one.
- ALWAYS delete tests that no longer protect anything. NEVER reduce meaningful test coverage to satisfy a test-to-product-code size ratio.
- NEVER write a GPU test unless it checks GPU state a CPU test can't see and running Radia wouldn't reliably show the bug. Mark it `#[ignore]`, and run `just test-gpu -p <crate>` when you change that behavior. When one fails, fix the bug it found; delete it only when the behavior it covers is gone.

## Performance

- ALWAYS measure before and after when you change code that runs often. Look for a faster approach, and keep it only if the results show a real gain.
- PREFER native SIMD (`std::arch` intrinsics with runtime feature detection and a portable fallback for x86_64 and aarch64) only when representative benchmarks demonstrate a meaningful gain. Confirm that the improvement matters to a real workload and does not cause a meaningful regression on other supported architectures.
- ALWAYS time with no builds or tests running. Record the commit, hardware, settings and results, plus the driver for GPU timings, in the PR description.
- ALWAYS write CPU benchmarks with Divan in the crate's `benches/main.rs`. NEVER put them in `src/` or ignored tests.
- PREFER reporting frame-time distribution, including 1% lows, alongside average FPS for graphics performance work. Record resolution, scene, graphics settings, CPU/GPU, driver and relevant memory use so results can be reproduced.

## Project

- ALWAYS write code for Windows, Linux and macOS, with the platform abstractions that needs. Run and debug Radia only on Windows; passing CI on Linux or macOS doesn't prove window, input or GPU code works there.
- ALWAYS use Linear for issues, game design, the roadmap, feature lists and designs for unbuilt features. NEVER open GitHub issues for Radia; the global issue-writing rules still apply. Move existing documents or issues to Linear only when asked.
