// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

struct MotionParams {
    current_inverse: mat4x4f,
    previous_from_current: mat4x4f,
    jitter_ndc: vec2f,
    clear_depth: f32,
    history_valid: f32,
}

@group(0) @binding(0) var depth: texture_depth_2d;
@group(0) @binding(1) var<uniform> params: MotionParams;
@group(0) @binding(2) var reactive: texture_2d<u32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let xy = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(xy * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) pixel: vec4f) -> @location(0) vec4f {
    let coord = vec2i(pixel.xy);
    // Do not store a valid depth for moving geometry: both this frame's
    // reprojection and subsequent history samples must reject these pixels.
    if (textureLoad(reactive, coord, 0).r & 1u) != 0u { return vec4f(0.0); }
    let z = textureLoad(depth, coord, 0);
    if z == params.clear_depth { return vec4f(0.0); }
    let ndc = pixel.xy / vec2f(textureDimensions(depth)) * vec2f(2.0, -2.0)
        + vec2f(-1.0, 1.0) - params.jitter_ndc;
    let clip = vec4f(ndc, z, 1.0);
    let homogeneous = params.current_inverse * clip;
    if !(homogeneous.w > 0.0) { return vec4f(0.0); }
    let current_depth = 1.0 / homogeneous.w;
    let previous = params.previous_from_current * clip;
    if params.history_valid == 0.0 || !(previous.w > 0.0)
        || previous.z < 0.0 || previous.z > previous.w {
        return vec4f(0.0, 0.0, 0.0, current_depth);
    }
    let motion = (previous.xy / previous.w - ndc) * vec2f(0.5, -0.5);
    return vec4f(motion, previous.w * current_depth, current_depth);
}
