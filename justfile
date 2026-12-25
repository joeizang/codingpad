# Build and test every component (.NET 10 SDK and Rust components rust-analyzer and rust-src required).
# CI runs these same recipes (D63).
set windows-shell := ["powershell.exe", "-NoLogo", "-Command"]

python := if os() == "windows" { "python" } else { "python3" }

default:
    @just --list

check:
    npm --prefix apps/desktop ci
    npm --prefix apps/desktop run build
    npm --prefix apps/desktop test
    uv run --offline --no-project --no-config --no-python-downloads python -m unittest discover -s tests/python -v
    uv run --offline --no-project --no-config --no-python-downloads python -m unittest discover -s tests/dotnet -v
    cargo fmt --all -- --check
    cargo fmt --manifest-path runtimes/rust/codingpad/Cargo.toml -- --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo clippy --manifest-path runtimes/rust/codingpad/Cargo.toml --all-targets --locked -- -D warnings
    cargo test --workspace --locked
    cargo test -p codingpad-kernel-core --test language_server rust_code_intelligence_maps_shadow_edits_and_compiler_errors --locked -- --ignored
    cargo test --manifest-path runtimes/rust/codingpad/Cargo.toml --locked
    npm --prefix apps/desktop run tauri -- build --debug --no-bundle

run:
    npm --prefix apps/desktop ci
    npm --prefix apps/desktop run tauri -- dev

# The AppImage tool copies the libraries that programs load to usr/lib. LLDB finds
# its own beside it, and a second copy would add 33 MB.
export LINUXDEPLOY_EXCLUDED_LIBRARIES := "liblldb.so;libpython312.so"

# Build this platform's installer under target/release/bundle (D29, D39).
bundle:
    npm --prefix apps/desktop ci
    {{python}} tools/fetch-dncdbg.py --bundle-config
    {{python}} tools/fetch-debugpy.py --bundle-config
    {{python}} tools/fetch-codelldb.py --bundle-config
    npm --prefix apps/desktop run tauri -- build --config "{{justfile_directory()}}/target/bundle-tools/tauri.conf.json"

# Measure performance targets (D38, D48, D55). Needs a desktop session; Windows skips app metrics.
bench:
    npm --prefix apps/desktop ci
    npm --prefix apps/desktop run tauri -- build --no-bundle
    cargo run --release --locked -p codingpad-kernel-core --bin codingpad-bench

# Optional native UI smoke: install tauri-driver and the platform WebDriver first.
# For a headless Linux desktop, prefix the command with xvfb-run.
smoke application="target/debug/codingpad-desktop":
    uv run --offline --no-project --no-config --no-python-downloads python tools/smoke-desktop.py {{quote(application)}}

# Download and verify netcoredbg into target/tools/netcoredbg for local C# debugging.
fetch-netcoredbg:
    uv run --offline --no-project --no-config --no-python-downloads python tools/fetch-netcoredbg.py

# Download and verify the default C# debug adapter.
fetch-dncdbg:
    uv run --offline --no-project --no-config --no-python-downloads python tools/fetch-dncdbg.py

# Download and verify the Python debug adapter.
fetch-debugpy:
    uv run --offline --no-project --no-config --no-python-downloads python tools/fetch-debugpy.py

# Download and verify the Rust debug adapter.
fetch-codelldb:
    uv run --offline --no-project --no-config --no-python-downloads python tools/fetch-codelldb.py
