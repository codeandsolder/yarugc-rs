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
}

struct LaneRows {
    top: f32,
    first_depth: u32,
    count: u32,
    padding: u32,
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

fn relative(value: vec2u, origin: vec2u) -> f32 {
    let borrow = select(0u, 1u, value.x < origin.x);
    return f32(value.y - origin.y - borrow) * 4294967296.0 + f32(value.x - origin.x);
}

fn outside() -> Vertex {
    return Vertex(vec4f(2, 2, 0, 1), vec4f(0));
}

@vertex
fn vs(@builtin(vertex_index) vertex: u32, @builtin(instance_index) index: u32) -> Vertex {
    let event = intervals[index];
    if less(event.end, view.origin) || !less(event.start, view.end) ||
        event.depth < lane.first_depth || event.depth - lane.first_depth >= lane.count {
        return outside();
    }
    var color = 0xff9a9a9au;
    if event.scope_id < view.style_count {
        let style = styles[event.scope_id];
        if style.visible == 0u { return outside(); }
        color = style.color;
    }
    let start = select(event.start, view.origin, less(event.start, view.origin));
    let end = select(event.end, view.end, less(view.end, event.end));
    let x0 = view.left + relative(start, view.origin) * view.scale;
    let x1 = min(view.extent.x, max(x0 + 1.0, view.left + relative(end, view.origin) * view.scale));
    let y = lane.top + f32(event.depth - lane.first_depth) * view.row_height;
    let y0 = y + 1.0;
    let y1 = min(view.extent.y, max(y0, y + view.row_height - 1.0));
    if x0 >= x1 || y0 >= y1 { return outside(); }
    let corners = array<vec2f, 6>(vec2f(0,0), vec2f(1,0), vec2f(0,1), vec2f(0,1), vec2f(1,0), vec2f(1,1));
    let pixel = mix(vec2f(x0, y0), vec2f(x1, y1), corners[vertex]);
    let clip = pixel * vec2f(2.0, -2.0) / view.extent + vec2f(-1, 1);
    return Vertex(vec4f(clip, 0, 1), unpack4x8unorm(color));
}

@fragment
fn fs(input: Vertex) -> @location(0) vec4f {
    return vec4f(input.color.rgb * input.color.a, input.color.a);
}
