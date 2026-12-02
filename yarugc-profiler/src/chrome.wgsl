// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0
struct Output {
    @builtin(position) position: vec4f,
    @location(0) color: vec4f,
}
@vertex
fn vs(@builtin(vertex_index) vertex: u32, @location(0) bounds: vec4f, @location(1) color: vec4f) -> Output {
    let corners = array<vec2f, 6>(vec2f(0,0), vec2f(1,0), vec2f(0,1), vec2f(0,1), vec2f(1,0), vec2f(1,1));
    return Output(vec4f(mix(bounds.xy, bounds.zw, corners[vertex]), 0, 1), color);
}
@fragment
fn fs(in: Output) -> @location(0) vec4f {
    return in.color;
}

