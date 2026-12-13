#!/usr/bin/env bash
# The browser-runtime and release feature-matrix scopes exclude crates whose
# native test/example targets cannot build for the browser.
wasm_package_excludes() {
    printf '%s\n' \
        --exclude yarugc_ui_core \
        --exclude yarugc_ui_testing \
        --exclude yarugc_widgets \
        --exclude yarugc_winit \
        --exclude yarugc_app \
        --exclude yarugc_views \
        --exclude demo_support \
        --exclude renderer-comparisons \
        --exclude yarugc-engine-tools \
        --exclude yarugc-profiler \
        --exclude yarugc-native-input
}
