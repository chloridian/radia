set windows-shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]
set default-list

fmt *args:
    cargo +nightly fmt --all {{ args }}

fmt-check *args:
    cargo +nightly fmt --all --check {{ args }}

clippy *args:
    cargo clippy --all-targets --all-features {{ args }} -- -D warnings

machete:
    cargo machete

check *args:
    cargo check --all-targets --all-features {{ args }}

build *args:
    cargo build --all-features {{ args }}

test *args:
    cargo nextest run --all-features --no-fail-fast --no-tests pass {{ args }}

# Run ignored tests, which need a GPU
test-gpu *args:
    cargo nextest run --all-features --no-fail-fast --run-ignored only {{ args }}

# Write an HTML coverage report to target/llvm-cov/html
cov *args:
    cargo llvm-cov nextest --all-features --html --no-tests pass {{ args }}

# Pass a crate and filter like this: just bench -p <crate> -- <filter>
bench *args:
    cargo bench --all-features --bench main {{ args }}

# Check licenses, bans, sources, and RustSec advisories
security:
    cargo deny --all-features check
