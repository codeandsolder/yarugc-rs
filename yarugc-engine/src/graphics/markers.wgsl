// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) color: vec4<f32>,
}

@vertex
fn vs(@builtin(vertex_index) vertex: u32,
      @location(0) center: vec2<f32>,
      @location(1) radii: vec2<f32>,
      @location(2) color: vec4<f32>) -> Vertex {
    let corners = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0),
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, 1.0));
    let corner = corners[vertex];
    return Vertex(vec4<f32>(center + radii * corner, 0.0, 1.0), corner, color);
}

@fragment
fn fs(input: Vertex) -> @location(0) vec4<f32> {
    let radial = length(input.local);
    let aa = max(fwidth(radial), 0.001);
    let outer = 1.0 - smoothstep(0.90 - aa, 0.90 + aa, radial);
    let inner = smoothstep(0.67 - aa, 0.67 + aa, radial);
    let center_dot = 1.0 - smoothstep(0.18 - aa, 0.18 + aa, radial);
    let alpha = max(outer * inner, center_dot) * input.color.a;
    return vec4<f32>(input.color.rgb * alpha, alpha);
}
