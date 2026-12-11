// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

struct Grid {
    scene_to_clip: mat4x4<f32>,
    plane_to_scene: mat4x4<f32>,
    half_extent: vec2<f32>,
    minor_step: f32,
    major_step: f32,
    base_color: vec4<f32>,
    minor_color: vec4<f32>,
    major_color: vec4<f32>,
};
@group(0) @binding(0) var<uniform> grid: Grid;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) plane: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vertex: u32) -> VertexOut {
    let corners = array<vec2<f32>, 6>(
        vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0),
        vec2(-1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)
    );
    let plane = corners[vertex] * grid.half_extent;
    return VertexOut(grid.scene_to_clip * grid.plane_to_scene * vec4(plane, 0.0, 1.0), plane);
}

// Coverage in pixel units, with unresolved frequencies faded rather than
// aliased. The derivative is taken before the discontinuous lattice wrap.
fn lattice(plane: vec2<f32>, step: f32) -> f32 {
    let uv = plane / step;
    let width = max(fwidth(uv), vec2(1e-6));
    let distance = abs(fract(uv + 0.5) - 0.5) / width;
    let coverage = (1.0 - smoothstep(vec2(0.25), vec2(1.15), distance))
        * (1.0 - smoothstep(vec2(0.12), vec2(0.5), width));
    return max(coverage.x, coverage.y);
}

@fragment
fn fs(input: VertexOut) -> @location(0) vec4<f32> {
    let minor = lattice(input.plane, grid.minor_step) * grid.minor_color.a;
    let major = lattice(input.plane, grid.major_step) * grid.major_color.a;
    let color = mix(mix(grid.base_color.rgb, grid.minor_color.rgb, minor), grid.major_color.rgb, major);
    return vec4(color, 1.0);
}
