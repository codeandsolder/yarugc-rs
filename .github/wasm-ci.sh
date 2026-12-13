#!/usr/bin/env bash
# Browser execution is project-specific; compiler, targets, cache, CLI and
# system Vulkan dependencies are all provisioned by the shared provider.
set -euo pipefail
# shellcheck source=.github/wasm-packages.sh
source .github/wasm-packages.sh
mapfile -t wasm_excludes < <(wasm_package_excludes)
target=wasm32-unknown-unknown
cargo test --workspace "${wasm_excludes[@]}" --locked --profile ci --target "$target" --all-features --no-run

browser_test() {
    CHROMEDRIVER=chromedriver WASM_BINDGEN_TEST_TIMEOUT=120 \
        cargo test --locked --profile ci --target "$target" "$@" \
        --config 'target.wasm32-unknown-unknown.runner="wasm-bindgen-test-runner"'
}
browser_test -p yarugc_dom --test browser_lifecycle
vulkaninfo --summary
export WASM_BINDGEN_TEST_WEBDRIVER_JSON="$PWD/.github/webdriver/vulkan.json"
browser_test -p yarugc --features readouts,web-input --test browser_gpu
browser_test -p yarugc-inspection-web --lib
