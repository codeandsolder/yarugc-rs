#!/usr/bin/env bash
# Native CI shares the strict runner's toolchain, cache and Cargo target.
set -euo pipefail

nextest=$(bash .ci-workflows/languages/tools/install.sh cargo-nextest "$RUNNER_TEMP/ci-nextest")
export PATH="$(dirname "$nextest"):$PATH"

# Retain the exact previous feature and test selectors.
CHECK_DOC_PATHS=true SKIP_RENDER_TESTS="" cargo nextest run --workspace --locked --cargo-profile ci --all-features --no-fail-fast

# Distinguish an absent dependency from a failed graph/pattern check.
reject_dependencies() {
    local graph=$1 pattern=$2 message=$3 result=0
    rg -q "$pattern" <<< "$graph" || result=$?
    case "$result" in
        0) printf '%s\n' "$message" >&2; return 1 ;;
        1) return 0 ;;
        *) return "$result" ;;
    esac
}

cargo check -p yarugc --locked --profile ci --lib
graph=$(cargo tree --locked -p yarugc --target x86_64-unknown-linux-gnu -e normal,build --prefix none --format '{p}')
reject_dependencies "$graph" '^(imaging_vello|imaging_vello_hybrid|imaging_vello_cpu|imaging_skia|vello_gpu) v' \
    'Backend-neutral YARUGC selected a concrete raster engine'
cargo test -p yarugc_imaging --locked --profile ci --no-default-features --lib selection_tests
graph=$(cargo tree --locked -p yarugc_views --no-default-features -e normal,build --prefix none)
reject_dependencies "$graph" '^tokio v' 'Backend-free views activate Tokio'

for package in yarugc_ui_core yarugc; do
    graph=$(cargo tree --locked -p "$package" --target x86_64-unknown-linux-gnu -e normal,build --prefix none --format '{p}')
    reject_dependencies "$graph" '^(yeslogic-fontconfig-sys|yarugc_diagnostics|tracing-subscriber|tracing-attributes|winit) v' \
        "$package unexpectedly activates host-only dependencies"
done
graph=$(cargo tree --locked -p yarugc_app --target x86_64-unknown-linux-gnu -e normal,build --prefix none --format '{p}')
reject_dependencies "$graph" '^(yarugc_diagnostics|tracing-subscriber) v' \
    'YARUGC activates diagnostics without an explicit request'

for package in yarugc-web-input yarugc_dom; do
    graph=$(cargo tree --locked -p "$package" --target wasm32-unknown-unknown -e normal,build --prefix none --format '{p}')
    reject_dependencies "$graph" '^(wgpu|yarugc_ui_core|yarugc_imaging|yarugc) v' \
        "$package unexpectedly activates retained GPU dependencies"
done
graph=$(cargo tree --locked -p yarugc_widgets --features svg --target x86_64-unknown-linux-gnu -e normal,build --prefix none --format '{p} {f}')
reject_dependencies "$graph" '^fontdb v[^ ]+ .*(fontconfig|memmap|fs)' 'SVG enabled host-owned font discovery'

xvfb-run -a cargo test -p yarugc_winit --locked --profile ci --lib native_window_lifecycle_and_gpu_recovery -- --ignored
xvfb-run -a cargo test -p yarugc-profiler --locked --profile ci --lib failed_profiler_device_rejects_visible_and_trace_only_frames -- --ignored
cargo test --workspace --locked --profile ci --all-features --test host_gpu --test reconstruction_gpu --test settings -- --ignored --test-threads=1
cargo test -p yarugc-engine-tools --locked --profile ci --lib -- --ignored --test-threads=1
cargo nextest run -p tree_arena --locked --cargo-profile ci --no-fail-fast --no-default-features
cargo test --doc --workspace --locked --profile ci --all-features --no-fail-fast
