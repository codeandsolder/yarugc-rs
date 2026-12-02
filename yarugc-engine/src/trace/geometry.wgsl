// Fixed 24-byte records written directly by CPU scope guards.
// Split u64 timestamps into little-endian 32-bit words. Subtract the origin
// before converting to float; absolute uptime never becomes an f32.
struct Interval {
    start: vec2u,
    end: vec2u,
    scope_id: u32,
    depth: u32,
}

struct Viewport {
    origin: vec2u,
    end: vec2u,
    extent: vec2f,
    left: f32,
    row_height: f32,
    scale: f32,
    style_count: u32,
    padding0: u32,
    padding1: u32,
    gpu_origin: vec2u,
    gpu_end: vec2u,
    gpu_scale: f32,
    gpu_anchor: u32,
    gpu_enabled: u32,
    gpu_padding: u32,
}

struct LaneRows {
    top: f32,
    first_depth: u32,
    count: u32,
    clock: u32,
}

struct ScopeStyle {
    color: u32,
    visible: u32,
}

@group(0) @binding(0) var<uniform> view: Viewport;
@group(0) @binding(1) var<uniform> lane: LaneRows;
@group(0) @binding(2) var<storage, read> styles: array<ScopeStyle>;
@group(1) @binding(0) var<storage, read> intervals: array<Interval>;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) @interpolate(flat) color: vec4f,
}

fn less(a: vec2u, b: vec2u) -> bool {
    return a.y < b.y || (a.y == b.y && a.x < b.x);
}

fn difference(value: vec2u, origin: vec2u) -> vec2u {
    let borrow = select(0u, 1u, value.x < origin.x);
    return vec2u(value.x - origin.x, value.y - origin.y - borrow);
}

fn relative(value: vec2u, origin: vec2u) -> f32 {
    let delta = difference(value, origin);
    return f32(delta.y) * 4294967296.0 + f32(delta.x);
}

// Flip the sign bit before unsigned comparison, retaining exact signed
// relative ordering without requiring shader i64 support.
fn before(a: vec2u, b: vec2u, signed_clock: bool) -> bool {
    let mask = select(0u, 0x80000000u, signed_clock);
    return less(vec2u(a.x, a.y ^ mask), vec2u(b.x, b.y ^ mask));
}

fn outside() -> Vertex {
    return Vertex(vec4f(2, 2, 0, 1), vec4f(0));
}

struct Rectangle {
    bounds: vec4f,
    color: u32,
    visible: bool,
}

fn rectangle(index: u32) -> Rectangle {
    var event = intervals[index];
    let device_clock = lane.clock != 0u;
    var origin = view.origin;
    var limit = view.end;
    var scale = view.scale;
    if device_clock {
        if view.gpu_enabled == 0u || less(event.end, event.start) { return Rectangle(vec4f(0), 0u, false); }
        let anchor = intervals[view.gpu_anchor];
        if anchor.scope_id == 0u { return Rectangle(vec4f(0), 0u, false); }
        event.start = difference(event.start, anchor.start);
        event.end = difference(event.end, anchor.start);
        origin = view.gpu_origin;
        limit = view.gpu_end;
        scale = view.gpu_scale;
    }
    if before(event.end, origin, device_clock) || !before(event.start, limit, device_clock) ||
        event.depth < lane.first_depth || event.depth - lane.first_depth >= lane.count {
        return Rectangle(vec4f(0), 0u, false);
    }
    var color = 0xff9a9a9au;
    if event.scope_id < view.style_count {
        let style = styles[event.scope_id];
        if style.visible == 0u { return Rectangle(vec4f(0), 0u, false); }
        color = style.color;
    }
    let start = select(event.start, origin, before(event.start, origin, device_clock));
    let end = select(event.end, limit, before(limit, event.end, device_clock));
    let x0 = view.left + relative(start, origin) * scale;
    let x1 = min(view.extent.x, max(x0 + 1.0, view.left + relative(end, origin) * scale));
    let y = lane.top + f32(event.depth - lane.first_depth) * view.row_height;
    let y0 = y + 1.0;
    let y1 = min(view.extent.y, max(y0, y + view.row_height - 1.0));
    if x0 >= x1 || y0 >= y1 { return Rectangle(vec4f(0), 0u, false); }
    return Rectangle(vec4f(x0, y0, x1, y1), color, true);
}

@vertex
fn vs(@builtin(vertex_index) vertex: u32, @builtin(instance_index) index: u32) -> Vertex {
    let rect = rectangle(index);
    if !rect.visible { return outside(); }
    let corners = array<vec2f, 6>(vec2f(0,0), vec2f(1,0), vec2f(0,1), vec2f(0,1), vec2f(1,0), vec2f(1,1));
    let pixel = mix(rect.bounds.xy, rect.bounds.zw, corners[vertex]);
    let clip = pixel * vec2f(2.0, -2.0) / view.extent + vec2f(-1, 1);
    return Vertex(vec4f(clip, 0, 1), unpack4x8unorm(rect.color));
}

@fragment
fn fs(input: Vertex) -> @location(0) vec4f {
    return vec4f(input.color.rgb * input.color.a, input.color.a);
}
