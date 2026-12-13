#!/usr/bin/env bash
# Release-only feature and platform checks; shared CI owns all infrastructure.
set -euo pipefail
mode=${1:?expected clippy, check, test or doc}
target=${2:-}
# shellcheck source=.github/wasm-packages.sh
source .github/wasm-packages.sh
mapfile -t wasm_excludes < <(wasm_package_excludes)
common=(--workspace --locked --profile ci)
if [[ -n $target ]]; then
    [[ $target == wasm32-unknown-unknown ]]
    common+=("${wasm_excludes[@]}" --target "$target")
fi
case "$mode" in
    clippy)
        for debug_assertions in true false; do
            CARGO_PROFILE_CI_DEBUG_ASSERTIONS="$debug_assertions" cargo hack clippy "${common[@]}" --optional-deps --each-feature -- -D warnings
            CARGO_PROFILE_CI_DEBUG_ASSERTIONS="$debug_assertions" cargo hack clippy "${common[@]}" --optional-deps --each-feature --tests --benches --examples -- -D warnings
        done
        ;;
    check)
        for debug_assertions in true false; do
            CARGO_PROFILE_CI_DEBUG_ASSERTIONS="$debug_assertions" cargo hack check "${common[@]}" --ignore-private --optional-deps --each-feature
        done
        ;;
    test)
        skip_render=''
        if [[ ${RUNNER_OS:-} == Windows ]]; then skip_render=1; fi
        CHECK_DOC_PATHS=true SKIP_RENDER_TESTS="$skip_render" cargo nextest run --workspace --locked --cargo-profile ci --all-features --no-fail-fast
        cargo nextest run -p tree_arena --locked --cargo-profile ci --no-fail-fast --no-default-features
        cargo test --doc --workspace --locked --profile ci --all-features --no-fail-fast
        ;;
    doc)
        export RUSTDOCFLAGS='--cfg docsrs -D warnings'
        cargo doc --workspace --locked --profile ci --all-features --no-deps --document-private-items -Zunstable-options -Zrustdoc-scrape-examples
        cargo doc -p tree_arena --locked --profile ci --no-default-features --document-private-items -Zunstable-options -Zrustdoc-scrape-examples
        ;;
    *) echo "Unknown release CI operation: $mode" >&2; exit 2 ;;
esac
