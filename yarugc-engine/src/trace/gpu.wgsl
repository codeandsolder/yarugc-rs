// Resolve native tick pairs without CPU conversion or readback. Each
// workgroup lane writes a strided subset and contributes to frame bounds.
struct ScopeMeta {
    id: u32,
    depth: u32,
}

struct ResolveParams {
    base: u32,
    count: u32,
    padding: vec2u,
}

struct Interval {
    start: vec2u,
    end: vec2u,
    scope_id: u32,
    depth: u32,
}

@group(0) @binding(0) var<storage, read> ticks: array<vec2u>;
@group(0) @binding(1) var<storage, read> metadata: array<ScopeMeta>;
@group(0) @binding(2) var<uniform> params: ResolveParams;
@group(0) @binding(3) var<storage, read_write> intervals: array<Interval>;

var<workgroup> minima: array<vec2u, 64>;
var<workgroup> maxima: array<vec2u, 64>;
var<workgroup> counts: array<u32, 64>;

fn less(a: vec2u, b: vec2u) -> bool {
    return a.y < b.y || (a.y == b.y && a.x < b.x);
}

@compute @workgroup_size(64)
fn pack(@builtin(local_invocation_index) lane: u32) {
    var low = vec2u(0xffffffffu);
    var high = vec2u(0u);
    var valid = 0u;
    for (var index = lane; index < params.count; index += 64u) {
        let start = ticks[index * 2u];
        let end = ticks[index * 2u + 1u];
        let scope = metadata[index];
        // Counter widths vary by device; never guess a wrap modulus.
        let usable = !less(end, start);
        let depth = select(0xffffffffu, scope.depth, usable);
        intervals[params.base + 1u + index] = Interval(start, end, scope.id, depth);
        if usable {
            low = select(low, start, less(start, low));
            high = select(high, end, less(high, end));
            valid += 1u;
        }
    }
    minima[lane] = low;
    maxima[lane] = high;
    counts[lane] = valid;
    workgroupBarrier();

    for (var stride = 32u; stride > 0u; stride /= 2u) {
        if lane < stride {
            let other = lane + stride;
            minima[lane] = select(minima[lane], minima[other], less(minima[other], minima[lane]));
            maxima[lane] = select(maxima[lane], maxima[other], less(maxima[lane], maxima[other]));
            counts[lane] += counts[other];
        }
        workgroupBarrier();
    }
    if lane == 0u {
        // Summary has the same 24-byte layout. scope_id is the valid count.
        let first = select(vec2u(0u), minima[0], counts[0] != 0u);
        intervals[params.base] = Interval(first, maxima[0], counts[0], 0u);
    }
}
