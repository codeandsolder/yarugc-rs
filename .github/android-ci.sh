#!/usr/bin/env bash
# Qualify every Android cdylib example under cargo-apk's NDK environment.
set -euo pipefail
package=yarugc_app
metadata=$(cargo metadata --locked --no-deps --format-version 1)
targets=$(jq -ce --arg package "$package" '
    [.packages[] | select(.name == $package)] |
    if length != 1 then error("Expected exactly one Android package") else .[0] end |
    [.targets[] | select((.kind | index("example")) and (.crate_types | index("cdylib")))] |
    if length == 0 then error("No Android cdylib examples") else . end
' <<< "$metadata")
mapfile -t examples < <(jq -r '.[].name' <<< "$targets")
# Preserve the existing feature baseline and include any new declared
# example prerequisites rather than silently skipping newly added examples.
features=$(jq -r '[.[] | .["required-features"][]?] + ["async", "svg"] | unique | join(",")' <<< "$targets")
selectors=()
for example in "${examples[@]}"; do selectors+=(--example "$example"); done
printf 'Android qualification targets: %s\n' "${examples[*]}"
# The selection mode is useful for source-only contract verification.
if [[ ${1:-} == --list ]]; then
    printf '%s\n' "${examples[@]}"
    exit 0
fi
[[ $# == 0 ]]
cargo apk -- check --locked --profile ci --features "$features" -p "$package" "${selectors[@]}"
