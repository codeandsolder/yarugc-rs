// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

struct Params {
    output: vec2<u32>,
    jitter: vec2<f32>,
    // History weight, relative depth tolerance, absolute tolerance, valid.
    temporal: vec4<f32>,
}

@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: Params;
@group(0) @binding(2) var motion: texture_2d<f32>;
@group(0) @binding(3) var history: texture_2d<f32>;
@group(0) @binding(4) var history_depth: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(xy * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn scene_texel(p: vec2<i32>) -> vec4<f32> {
    return textureLoad(scene, clamp(p, vec2<i32>(0), vec2<i32>(textureDimensions(scene)) - 1), 0);
}

// Integrate the exact source-pixel overlap. This is a true box resolve,
// including nonintegral scale factors and odd scene/output dimensions.
@fragment
fn ssaa(@builtin(position) pixel: vec4<f32>) -> @location(0) vec4<f32> {
    let source = vec2<f32>(textureDimensions(scene));
    let ratio = source / vec2<f32>(params.output);
    let lo = (pixel.xy - vec2<f32>(0.5)) * ratio;
    let hi = min(lo + ratio, source);
    let first = vec2<i32>(floor(lo));
    let end = vec2<i32>(ceil(hi));
    var total = vec4<f32>(0.0);
    for (var y = first.y; y < end.y; y++) {
        for (var x = first.x; x < end.x; x++) {
            let at = vec2<f32>(f32(x), f32(y));
            let overlap = max(vec2<f32>(0.0), min(at + 1.0, hi) - max(at, lo));
            total += scene_texel(vec2<i32>(x, y)) * overlap.x * overlap.y;
        }
    }
    let area = hi - lo;
    return total / (area.x * area.y);
}

fn bilinear_scene(p: vec2<f32>) -> vec4<f32> {
    let base = vec2<i32>(floor(p));
    let f = fract(p);
    let a = mix(scene_texel(base), scene_texel(base + vec2<i32>(1, 0)), f.x);
    let b = mix(scene_texel(base + vec2<i32>(0, 1)), scene_texel(base + vec2<i32>(1, 1)), f.x);
    return mix(a, b, f.y);
}

struct TemporalResult {
    @location(0) color: vec4<f32>,
    @location(1) depth: f32,
}

@fragment
fn temporal(@builtin(position) pixel: vec4<f32>) -> TemporalResult {
    let source = vec2<f32>(textureDimensions(scene));
    let uv = pixel.xy / vec2<f32>(params.output);
    // Positive jitter means that geometry moved right/down in the scene.
    // Undo that offset while reconstructing the unjittered output grid.
    let sample_at = uv * source + params.jitter - 0.5;
    let nearest = clamp(vec2<i32>(floor(sample_at + 0.5)), vec2<i32>(0), vec2<i32>(source) - 1);
    let data = textureLoad(motion, nearest, 0);
    let current = bilinear_scene(sample_at);
    let previous_uv = uv + data.xy;
    if params.temporal.w == 0.0 || !(data.z > 0.0 && data.w > 0.0)
        || !all(previous_uv >= vec2<f32>(0.0)) || !all(previous_uv < vec2<f32>(1.0)) {
        return TemporalResult(current, data.w);
    }

    // Reject each history tap independently; interpolating depth first would
    // allow colors from disoccluded geometry to leak across silhouette edges.
    let history_at = previous_uv * vec2<f32>(params.output) - 0.5;
    let base = vec2<i32>(floor(history_at));
    let f = fract(history_at);
    let max_coord = vec2<i32>(params.output) - 1;
    let tolerance = max(params.temporal.z, params.temporal.y * data.z);
    var history_sum = vec4<f32>(0.0);
    var accepted = 0.0;
    for (var y = 0; y < 2; y++) {
        for (var x = 0; x < 2; x++) {
            let tap = clamp(base + vec2<i32>(x, y), vec2<i32>(0), max_coord);
            let d = textureLoad(history_depth, tap, 0).r;
            if d > 0.0 && abs(d - data.z) <= tolerance {
                let w = select(1.0 - f.x, f.x, x == 1) * select(1.0 - f.y, f.y, y == 1);
                history_sum += textureLoad(history, tap, 0) * w;
                accepted += w;
            }
        }
    }
    if accepted <= 0.0 {
        return TemporalResult(current, data.w);
    }

    // Neighborhood bounds prevent stale color from surviving lighting and
    // coverage changes even if the geometric reprojection is still valid.
    var lo = current;
    var hi = current;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let c = scene_texel(nearest + vec2<i32>(x, y));
            lo = min(lo, c);
            hi = max(hi, c);
        }
    }
    let previous = clamp(history_sum / accepted, lo, hi);
    let weight = params.temporal.x * accepted;
    return TemporalResult(mix(current, previous, weight), data.w);
}
