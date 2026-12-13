The engine's Rust APIs and code follow idiomatic Rust conventions and the [Rust Style Guide](https://doc.rust-lang.org/style-guide/items.html), prioritizing clarity at the point of use, progressive disclosure, and restraint. Formatting and baseline lints live in `rustfmt.toml` and the workspace `Cargo.toml`. This guide covers what tooling does not enforce.

Apply these rules strictly to `pub` items at crate boundaries in `crates/*`. Use lighter judgment for private and `pub(crate)` helpers where a single caller already makes the intent obvious.

## Clarity at the point of use

Optimize for the reader at the call site, not the author at the definition. A call should read cleanly without jumping to the declaration.

- Prefer clarity over brevity. Avoid cryptic abbreviations (`tex_desc_sz`), and keep well-known domain terms (`uv`, `gpu`, `hdr`, `pbr`, `id`).
- Omit needless words. Do not repeat the type name in methods or fields, and omit `get_` on plain accessors.
- Name types and parameters by their role, not by vague buckets like `Manager`, `Helper`, `Handler`, `Utils`, or `Data`.

```rust
// Don't
struct TextureManager {
    texture_width: u32,
}
impl TextureManager {
    pub fn get_texture_width(&self) -> u32 { self.texture_width }
    pub fn create_texture_from_bytes(&mut self, data: &[u8]) -> TextureId { ... }
}

// Do
struct TexturePool {
    width: u32,
}
impl TexturePool {
    pub fn width(&self) -> u32 { self.width }
    pub fn insert(&mut self, bytes: &[u8]) -> TextureId { ... }
}
```

## Progressive disclosure and sensible defaults

Common operations should take minimal ceremony. Advanced configuration should stay out of sight until a caller asks for it.

- Provide `new` for the standard construction path when a type needs a constructor.
- Implement `Default` only when a meaningful, valid default exists. Do not add `Default` merely to make construction easier when it would create an invalid or misleading state.
- Group related configuration into a descriptor when it improves call-site clarity or when options form a cohesive configuration.
- Prefer a descriptor for multiple optional settings or a group of configuration values that callers commonly customize together.
- Do not introduce a builder or configuration struct solely to reduce the number of function parameters. A function with four clear, related parameters can be easier to use than an unnecessary descriptor.
- Avoid boolean arguments whose meaning is opaque at the call site. Replace them with an enum or a distinct method name.

```rust
// Don't
let pass = ShadowPass::new(device, 2048, 4, true, false, 0.005);

// Do
let pass = ShadowPass::new(device, ShadowConfig::default());

let pass = ShadowPass::new(
    device,
    ShadowConfig {
        resolution: 2048,
        cascades: 4,
        ..ShadowConfig::default()
    },
);
```

```rust
// Don't
camera.set_projection(true);

// Do
enum Projection {
    Perspective { fov_y: f32, near: f32 },
    Orthographic { height: f32, near: f32 },
}

camera.set_projection(Projection::Perspective { fov_y, near: Camera::NEAR });
```

## Make invalid states unrepresentable

Push invariants into types so misuse fails to compile instead of panicking or corrupting state at runtime.

- Use newtypes for IDs that can be confused and for values with domain rules (`ObjectId`, `ExposureEv`, `Meters`). Keep plain primitives for counts and sizes.
- Replace parallel `Option` fields and boolean flags with enums whose variants carry only the data valid in that state.
- Validate inputs in constructors returning `Result`, so every held value is already valid.
- Use typestate when an object has a strict lifecycle order (for example, an unconfigured builder that must finish before submission).

```rust
// Don't
struct CaptureJob {
    pending: bool,
    path: Option<PathBuf>,
    error: Option<CaptureError>,
}

// Do
enum CaptureJob {
    Pending { path: PathBuf },
    Completed { path: PathBuf },
    Failed(CaptureError),
}
```

## Ownership and cost signaling

Follow Rust's naming conventions so callers can see borrowing, ownership, fallibility, and mutation from the method name and signature.

| Prefix or form | Meaning                                                                                                      |
| -------------- | ------------------------------------------------------------------------------------------------------------ |
| `as_`          | Borrowed view or cheap borrowed conversion (`&self -> &T`)                                                   |
| `to_`          | Owned conversion from a borrowed value (`&self -> T`); it may allocate, but does not imply a particular cost |
| `into_`        | Consuming conversion (`self -> T`)                                                                           |
| `try_`         | Fallible operation returning `Result` or `Option`                                                            |
| `is_`, `has_`  | Cheap boolean query (`&self -> bool`)                                                                        |
| `&mut self`    | In-place mutation; pair with an owned variant only when needed                                               |

- Separate queries from mutations. A method that computes or inspects state should take `&self` and leave state unchanged.
- Return `Result<T, CrateError>` for recoverable failures using `thiserror` with variants callers can match and act on. Never fall back silently on invalid input.

```rust
// Don't
impl Transform {
    pub fn matrix(&mut self) -> Mat4 {
        self.recompute_if_dirty();
        self.cached_matrix
    }
}

// Do
impl Transform {
    #[must_use]
    pub fn to_mat4(&self) -> Mat4 { ... }
}
```

## Concrete types and generics

Prefer concrete types in function signatures so costs, lifetimes, and inference stay obvious at the call site.

- Accept `&str`, `&Path`, `&[T]`, or owned types directly by default.
- Use `impl AsRef<Path>` or `impl Into<...>` only at high-traffic boundaries where it removes real caller friction without hiding allocations or breaking type inference.
- Avoid generic trait bounds on internal helpers that have one concrete caller.

```rust
// Don't (hides allocation and hurts inference for little gain)
pub fn set_position<V: Into<Vec3>>(&mut self, pos: V) { ... }

// Do
pub fn set_position(&mut self, position: Vec3) { ... }
pub fn open(path: impl AsRef<Path>) -> Result<AssetFile, AssetError> { ... }
```

## Restraint and narrow APIs

Every `pub` item is a long-term commitment. Keep crate boundaries small, cohesive, and opinionated.

- Design for concrete callers in this repository, not hypothetical future users.
- Provide one obvious way to perform each operation. Do not add convenience wrappers or duplicate methods unless call sites prove the need.
- Avoid speculative traits. Introduce a trait only when at least two real implementations or a concrete test seam require it.
- Expose data through methods when invariants matter. Prefer public fields on simple value and configuration structs that have no invariants to protect; do not add getters and setters without a concrete reason.

## Unsafe Rust

- Avoid `unsafe` when safe Rust can meet the requirement without unreasonable cost or complexity.
- Keep `unsafe` blocks as small and localized as possible, and wrap repeated unsafe operations in a small safe abstraction when it makes the invariants easier to uphold.
- Follow `AGENTS.md` for mandatory `// SAFETY:` comments and untrusted-input rules.

## Traits, attributes, and exhaustiveness

- Derive standard traits on `pub` value types when meaningful: `Debug`, `Clone`, `Copy`, `PartialEq`, `Eq`, `Hash`, and `Default`. Derive `Default` only when a meaningful, valid default exists.
- Put `#[must_use]` on pure functions, builders, and types whose return value would be a bug to ignore.
- Avoid `#[non_exhaustive]` while crates are workspace-internal. Exhaustive `match` across `apps/viewer` lets the compiler catch every unhandled variant when an enum grows.

## Logging and tracing

The engine uses `tracing` for logs and `profiler` for frame scopes. Keep logs structured, searchable, and low-noise.

- **Log levels**:
  - `error`: an operation failed and could not recover (device lost, corrupt asset, failed save).
  - `warn`: a recoverable issue or degraded path occurred (fallback used, skipped malformed item, slow threshold exceeded).
  - `info`: low-frequency lifecycle milestones (startup, adapter chosen, shader reloaded, capture saved).
  - `debug`: developer diagnostics for state transitions and configuration.
  - `trace`: high-volume detail for deep debugging; never enabled by default.
- **Structured fields over interpolation**: pass values as `snake_case` `tracing` fields (`%` for `Display`, `?` for `Debug`) instead of formatting them into the message string. Keep the message static so log aggregation and filtering work reliably.
- **Message style**: write short, lowercase phrases without a trailing period. Describe the event plainly (`"failed to open asset"`, `"reloaded shader"`).
- **Privacy and untrusted input**: never log raw untrusted payloads, full shader source, or secrets. Log bounded identifiers, counts, or sanitized error types.
- **Spans and profiler scopes**: name spans and scopes as short `snake_case` nouns or verb phrases matching the operation (`"render_frame"`, `"upload_texture"`), and avoid dynamic allocations in scope names.

```rust
// Don't
tracing::warn!("Failed to load shader {} because: {:?}.", path.display(), err);

// Do
tracing::warn!(path = %path.display(), error = %err, "failed to load shader");
```

## Slang style

Follow the Slang user guide and the official examples, not a transliteration of WGSL.

- Name types `PascalCase`, interfaces with an `I` prefix, and functions, variables and fields `camelCase`.
- Use Slang's types and intrinsics: `float3`, `float4x4`, `ConstantBuffer<T>`, `StructuredBuffer<T>`, `Texture2D<T>`, `mul`, `saturate`, `lerp`, `Sample`, `Load`.
- Mark entry points with `[shader("...")]`. Mark what other modules use `public`; leave the rest at the default `internal`.
- Put every global's `[[vk::binding(binding, group)]]` next to it, matching the Rust bind group layout.
- Put code that two programs share in a module at the top of `shaders/`, and keep one program per file under `passes/`.
- Keep a struct's fields in the order of its Rust `#[repr(C)]` counterpart. Leave out trailing Rust padding fields.
- Follow the comment rules in `AGENTS.md`.

## Rust style beyond tooling

`just fmt` enforces formatting, module sorting, and import grouping (`StdExternalCrate`, crate granularity). `rustc` enforces `unused_qualifications`, and Clippy enforces `absolute_paths`, `allow_attributes`, `let_underscore_must_use`, `self_named_module_files`, `undocumented_unsafe_blocks`, and `unused_result_ok`. Top-level file item order lives in `AGENTS.md`. Follow these conventions on top:

- **`impl` order**: place the inherent `impl` immediately after its type, followed by standard library trait impls (`Default`, `From`, `TryFrom`, `Display`, `Drop`), then crate trait impls.
- **Method order inside inherent `impl`**: constructors first (`new`, `from_*`, `with_*`), then primary operations, then accessors, then private helpers.
- **Derive order**: standard library traits first (`Debug`, `Clone`, `Copy`, `PartialEq`, `Eq`, `Hash`, `Default`), followed by external crate derives (`Serialize`, `Deserialize`, `Pod`, `Zeroable`).
- **Module files**: use `foo/mod.rs` for directory modules, matching the workspace `self_named_module_files` lint. Split files by responsibility, not by line count.
- **Simple enum comparisons**: prefer `==` over `matches!` for single-variant comparisons; reserve `matches!` for patterns with bindings or guards.
- **Assertions in tests**: use `assert_eq!` for unit variants and `assert_matches!` (from `std`) for every other pattern; never write `assert!(matches!(..))`.
- **Scoped clones for `move` closures**: use variable shadowing in a small block (`{ let state = state.clone(); move || ... }`) instead of `state_clone` names.
- **Doc comments**: when a public API needs a doc comment (see `AGENTS.md`), start with one concise sentence and skip rote `# Arguments`, `# Returns`, or `# Errors` sections. Document errors only when they change how callers recover, and avoid repeating the same explanation in an inline comment.
