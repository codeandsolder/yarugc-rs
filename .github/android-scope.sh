#!/usr/bin/env bash
# Use the complete local Cargo dependency graph, including optional and
# development dependencies, instead of maintaining a package-name allowlist.
set -euo pipefail
[[ $# == 2 ]] || { echo 'usage: android-scope.sh BASE HEAD' >&2; exit 2; }
root=$(git rev-parse --show-toplevel)
cd "$root"

graph=$(cargo metadata --locked --no-deps --format-version 1 | jq -ce --arg root "$root" '
    def closure($graph; $seen; $pending):
        if ($pending | length) == 0 then $seen
        else
            $pending[0] as $path |
            if ($seen | index($path)) != null then
                closure($graph; $seen; $pending[1:])
            elif ($graph | has($path)) then
                closure($graph; $seen + [$path]; $pending[1:] + $graph[$path])
            else error("Unmapped local dependency: " + $path)
            end
        end;
    .packages |
    map({
        key: (.manifest_path | sub("/Cargo.toml$"; "")),
        value: [.dependencies[].path | select(. != null)]
    }) | from_entries as $graph |
    {
        all: ($graph | keys),
        reachable: closure($graph; []; [$root + "/yarugc_app"])
    } | map_values(map(ltrimstr($root + "/")))
')
changes=$(git diff --no-renames --name-only -z "$1" "$2" | jq -Rs 'split("\u0000") | map(select(length > 0))')

# Unknown/global paths qualify conservatively. Only paths belonging to a
# known workspace member outside the dependency closure can skip Android.
jq -r --argjson graph "$graph" '
    def under($dir): . == $dir or startswith($dir + "/");
    any(.[]; . as $path |
        any($graph.reachable[]; . as $dir | $path | under($dir))
        or (any($graph.all[]; . as $dir | $path | under($dir)) | not)
    )
' <<< "$changes"
