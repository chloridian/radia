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

# Install the pinned Slang compiler into .tools/slang
[windows]
slang:
    $ErrorActionPreference = 'Stop'; \
    $ProgressPreference = 'SilentlyContinue'; \
    $pin = Get-Content crates/render/slang-version.txt; \
    $version = $pin[0].Trim(); \
    $directory = ".tools/slang/$version"; \
    if (Test-Path "$directory/bin/slangc.exe") { Write-Host "Slang $version is installed"; exit 0 }; \
    $entry = ($pin | Select-Object -Skip 1 | Where-Object { $_ -like '*-windows-x86_64.zip *' } | Select-Object -First 1).Split(' '); \
    $archive = ".tools/slang/$($entry[0])"; \
    New-Item -ItemType Directory -Force .tools/slang | Out-Null; \
    Invoke-WebRequest "https://github.com/shader-slang/slang/releases/download/v$version/$($entry[0])" -OutFile $archive; \
    $hash = [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash([IO.File]::ReadAllBytes([IO.Path]::GetFullPath($archive)))).Replace('-', ''); \
    if ($hash -ine $entry[1]) { Remove-Item $archive; throw "SHA-256 mismatch for $($entry[0])" }; \
    New-Item -ItemType Directory -Force $directory | Out-Null; \
    & "$env:SystemRoot\System32\tar.exe" -xf $archive -C $directory; \
    if ($LASTEXITCODE -ne 0) { throw "failed to extract $($entry[0])" }; \
    Remove-Item $archive; \
    Write-Host "Installed Slang $version"

# Install the pinned Slang compiler into .tools/slang
[unix]
slang:
    #!/usr/bin/env sh
    set -eu
    version=$(head -n 1 crates/render/slang-version.txt)
    directory=".tools/slang/$version"
    if [ -x "$directory/bin/slangc" ]; then
        echo "Slang $version is installed"
        exit 0
    fi
    case "$(uname -s)-$(uname -m)" in
        Linux-x86_64) pattern='-linux-x86_64-' ;;
        Darwin-arm64) pattern='-macos-aarch64.zip ' ;;
        *) echo "no Slang archive for $(uname -s)-$(uname -m)" >&2; exit 1 ;;
    esac
    entry=$(tail -n +2 crates/render/slang-version.txt | grep -F -e "$pattern" | head -n 1)
    name=${entry% *}
    hash=${entry#* }
    mkdir -p "$directory"
    archive=".tools/slang/$name"
    curl --fail --location --silent --show-error "https://github.com/shader-slang/slang/releases/download/v$version/$name" --output "$archive"
    if [ "$(shasum -a 256 "$archive" | cut -d ' ' -f 1)" != "$hash" ]; then
        rm -f "$archive"
        rm -rf "$directory"
        echo "SHA-256 mismatch for $name" >&2
        exit 1
    fi
    case "$name" in
        *.zip) unzip -q "$archive" -d "$directory" ;;
        *) tar -xzf "$archive" -C "$directory" ;;
    esac
    rm "$archive"
    echo "Installed Slang $version"
