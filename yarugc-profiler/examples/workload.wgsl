// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

@group(0) @binding(0) var<storage, read_write> output: array<u32>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3u) {
    var a = id.x + 1u;
    for (var i = 0u; i < 128u; i++) {
        a = (a ^ (a >> 13u)) * 1664525u + 1013904223u;
    }
    output[id.x] = a;
}

