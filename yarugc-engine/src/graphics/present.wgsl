// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

@group(0) @binding(0) var source: texture_2d<f32>;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vs(@builtin(vertex_index) index: u32) -> Vertex {
    let xy = vec2f(f32((index << 1u) & 2u), f32(index & 2u));
    return Vertex(vec4f(xy * 2.0 - 1.0, 0.0, 1.0), vec2f(xy.x, 1.0 - xy.y));
}

@fragment
fn fs(input: Vertex) -> @location(0) vec4f {
    let extent = vec2i(textureDimensions(source));
    let p = clamp(vec2i(input.uv * vec2f(extent)), vec2i(0), extent - 1);
    return textureLoad(source, p, 0);
}
