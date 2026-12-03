Radia is an original, desktop-only social game where friends spend time together in small, beautiful, well-made places. It runs on its own engine, written in Rust on `wgpu`. Second Life, IMVU, VRChat and s&box are sources of ideas; Radia's own needs decide its design.

Rules start with a keyword. ALWAYS and NEVER have no exceptions. PREFER and AVOID are defaults; break one only for a reason you state in your report.

## Targets

- 60 fps at 1080p on an RTX 2060 with 6 GB, and roughly 2016 to 2018 graphics.
- ALWAYS check recent papers, talks and open implementations before choosing a rendering technique, including ones no released game uses yet. Choose by quality per cost measured on the RTX 2060, not by age or popularity.

## Commands

- `just` lists every recipe.
- ALWAYS run `just fmt`, `just clippy` and `just test -p <crate>` after a code change. NEVER run `cargo fmt`; `rustfmt.toml` needs the nightly rustfmt that `just fmt` uses.
- NEVER assume a clippy warning or test failure was already there. Fix it or report it.
- `just test-gpu -p <crate>` runs the ignored GPU tests. `just bench -p <crate> -- <filter>` runs the Divan benchmarks.
- `cargo run` hot-reloads WGSL and serves MCP on `127.0.0.1:47100/mcp`. `cargo run -- --headless` does the same off-screen. `cargo run --release` embeds WGSL and serves MCP only with `--mcp`.
- ALWAYS read `docs/live-checks.md` before a live check, a profile or a benchmark.
- If a command is broken, report that check as not run and continue with work that doesn't depend on it.
- NEVER change the toolchain, `justfile`, CI, lint or formatting settings unless asked.

## Workflow

1. Find the concept that owns the change and extend the code that already does part of the job. If the structure gets in the way, fix the structure first.
2. Treat anything hard to reverse or that other systems depend on as an architectural change, including a new crate or Cargo dependency. Compare alternatives and write a spec in `docs/plans/`: data and ownership, interfaces, lifecycle, limits, failures and reasons. NEVER code it before the project owner approves the spec.
3. Delete everything the change leaves unused. `just machete` finds unused dependencies.
4. Report what changed, each check's result, any check you skipped and why, what you checked live, and what the project owner should try. For a simple feature, describe the approach in a few lines. If tests changed, include the ratio of test lines to product lines. List every new `pub` item another crate can use, with its reason.
5. Call the feature "ready to try". NEVER call it done or finished; the project owner decides that after using it.

Git ignores `docs/plans/`, so other worktrees don't have it. Put what a delegated task needs in its brief. Once a feature is built, move the lasting facts agents need into this file and delete its spec.

## Architecture

- ALWAYS read the matching file in `docs/architecture/` before adding a dependency, moving work between crates, or changing threads, rendering, profiling or MCP: `overview.md` (crate ownership, allowed dependencies, conventions, build modes), `data-flow.md`, `rendering.md`, `profiling.md` or `mcp.md`.
- ALWAYS answer every `FromRender::Ready` with exactly one `ToRender::Frame` or `ToRender::Skip`.
- ALWAYS declare dependencies in the root `[workspace.dependencies]` and use them with `.workspace = true`. PREFER `default-features = false` with only the features in use. Run `just security` after adding one.

## Design

- ALWAYS give authoritative mutable state one owner. Share it between threads through immutable snapshots or messages. AVOID broad locks.
- ALWAYS validate a change and everything it depends on before applying it, so a failure leaves the state and its indexes consistent.
- ALWAYS give every CPU memory, GPU memory and disk resource one owner, a clear lifetime and a budget.
- ALWAYS size budgets, batches and worker counts from the machine's hardware, and use spare capacity when it makes Radia faster. Give each limit a measurable reason.
- NEVER run blocking or expensive work on the UI or render thread. Make long work cancelable.
- ALWAYS bound queues and work in progress, and define what happens when they're full.
- PREFER packed layouts for data that's used often or exists in large numbers, and measure the result. Keep other data simple.

## Code

- NEVER write comments or doc comments other than copyright and license notices, `unsafe` blocks included. Remove them from code you change. Make the code explain itself through names, types and structure.
- ALWAYS give each file one responsibility and group files by concept. Split by responsibility, not length.
- PREFER putting code that sibling modules share in their parent's `mod.rs` or its own module. AVOID one sibling importing from another.
- ALWAYS order each file as inner attributes, module declarations, imports and re-exports, constants and statics, type aliases, types with their impls, free functions, then tests.
- ALWAYS put `use` at module scope, under the same `#[cfg(..)]` as the code that needs it.
- ALWAYS import clearly named types and traits directly, such as `HashMap`. For free functions and generic names, import the module and write `mem::take` or `io::Result`.
- NEVER write more than one module in a path outside `use`: `wgpu::Buffer`, not `std::time::Duration::from_secs`. NEVER use `super` more than once; use `crate::` for anything higher.
- PREFER the smallest visibility that works. AVOID `pub` on items only one module uses.
- PREFER newtypes for IDs that are easy to mix up and for values with their own rules. Use primitives for counts and sizes.
- PREFER enum variants that carry their own data over flags and `Option` fields for states that can't happen together.
- PREFER fixing the code over `#[expect]` on a lint. Clippy already rejects `#[allow]`.

## Errors and logging

- ALWAYS treat files, downloaded data, user content and MCP input as untrusted. Return an error for malformed or very large input, without crashing, stalling or unbounded memory use.
- NEVER use `unwrap`, `expect`, unchecked arithmetic, or indexing or slicing that can panic unless the code already guarantees they're safe. NEVER base that guarantee on untrusted input.
- ALWAYS define typed errors with `thiserror` in `crates/`. `anyhow` belongs only in `apps/viewer`.
- ALWAYS log each error once, where it's handled, and show users the failures that affect them.
- ALWAYS count events or rate-limit logs in code that runs per frame or per object.

## Testing

- NEVER test visuals, the interface, or how the camera and input feel; check them by running Radia. For those changes, adding no test is a complete answer.
- ALWAYS test likely bugs that are hard to notice while using Radia: untrusted input, permissions, concurrency, cancellation, state that must stay consistent, and recovery after failures.
- ALWAYS make each test protect one behavior, at the lowest level that can catch it and at no other. AVOID testing private details.
- PREFER tables for cases that differ only in data. PREFER property-based tests where operations interact, such as reordering or ID reuse, with valid inputs and repeatable failures.
- NEVER wait a fixed time in a test; wait for a signal that work is done. Use a controlled clock for deadlines.
- ALWAYS name tests `<subject>_<outcome>`, such as `full_queue_rejects_upload`. Put them at the end of the file they cover, in a sibling `<name>_tests.rs` when they crowd the code, or in the module's `tests/` folder if it has one.
- ALWAYS delete tests that no longer protect anything. If a change adds more test code than product code, explain why in your report.
- NEVER write a GPU test unless it checks GPU state a CPU test can't see and running Radia wouldn't reliably show the bug. Mark it `#[ignore]`, and run `just test-gpu -p <crate>` when you change that behavior. When one fails, fix the bug it found; delete it only when the behavior it covers is gone.

## Performance

- ALWAYS measure before and after when you change code that runs often. Look for a faster approach, and keep it only if the results show a real gain.
- ALWAYS time with no builds or tests running. Record the commit, hardware, settings and results, plus the driver for GPU timings, in the PR description.
- ALWAYS write CPU benchmarks with Divan in the crate's `benches/main.rs`. NEVER put them in `src/` or ignored tests.

## Project

- ALWAYS write code for Windows, Linux and macOS, with the platform abstractions that needs. Run and debug Radia only on Windows; passing CI on Linux or macOS doesn't prove window, input or GPU code works there.
- ALWAYS use Linear for issues, game design, the roadmap, feature lists and designs for unbuilt features. NEVER open GitHub issues for Radia; the global issue-writing rules still apply. Move existing documents or issues to Linear only when asked.
