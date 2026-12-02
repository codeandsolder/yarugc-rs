// Appended to the interval geometry shader, so clipping/filtering and both
// clock domains are identical for bars and labels.
struct GlyphRange {
    offset: u32,
    count: u32,
}
struct Cell {
    position: vec2f,
    glyph: u32,
    color: u32,
}
struct Arguments {
    vertices: u32,
    instances: atomic<u32>,
    first_vertex: u32,
    first_instance: u32,
}
struct LabelView {
    cell_size: vec2f,
    capacity: u32,
    color: u32,
    range_count: u32,
    id_count: u32,
    padding: vec2u,
}
struct BlockRange {
    start: u32,
    count: u32,
    destination: u32,
    padding: u32,
}

@group(2) @binding(0) var<uniform> label_view: LabelView;
@group(2) @binding(1) var<storage, read> glyph_ranges: array<GlyphRange>;
@group(2) @binding(2) var<storage, read> glyph_ids: array<u32>;
@group(2) @binding(3) var<storage, read_write> cells: array<Cell>;
@group(2) @binding(4) var<storage, read_write> arguments: Arguments;
@group(2) @binding(5) var<uniform> block: BlockRange;

// A tightly packed 20-byte instance, also consumed as a vertex buffer.
struct PreparedRect {
    bounds: array<f32, 4>,
    color: u32,
}
@group(2) @binding(6) var<storage, read_write> rectangles: array<PreparedRect>;

fn write_rectangle(index: u32, rect: Rectangle) {
    var bounds = array<f32, 4>(2.0, 2.0, 2.0, 2.0);
    if rect.visible {
        let first = rect.bounds.xy * vec2f(2.0, -2.0) / view.extent + vec2f(-1, 1);
        let last = rect.bounds.zw * vec2f(2.0, -2.0) / view.extent + vec2f(-1, 1);
        bounds = array<f32, 4>(first.x, first.y, last.x, last.y);
    }
    rectangles[index] = PreparedRect(bounds, rect.color);
}

fn reserve_cells(count: u32) -> u32 {
    var start = atomicLoad(&arguments.instances);
    loop {
        if start > label_view.capacity || count > label_view.capacity - start {
            return 0xffffffffu;
        }
        let result = atomicCompareExchangeWeak(&arguments.instances, start, start + count);
        if result.exchanged { return start; }
        start = result.old_value;
    }
    return 0xffffffffu;
}

@compute @workgroup_size(64)
fn prepare_geometry(@builtin(workgroup_id) group: vec3u, @builtin(num_workgroups) shape: vec3u,
    @builtin(local_invocation_index) lane_index: u32) {
    let candidate = (group.y * shape.x + group.x) * 64u + lane_index;
    if candidate >= block.count { return; }
    let index = block.start + candidate;
    let rect = rectangle(index);
    write_rectangle(block.destination + candidate, rect);
    if !rect.visible || label_view.capacity == 0u || rect.bounds.z - rect.bounds.x < label_view.cell_size.x + 5.0 { return; }
    let scope = intervals[index].scope_id;
    if scope >= label_view.range_count { return; }
    let range = glyph_ranges[scope];
    if range.offset > label_view.id_count || range.count > label_view.id_count - range.offset { return; }
    let x = ceil(rect.bounds.x + 3.0);
    let y = floor((rect.bounds.y + rect.bounds.w - label_view.cell_size.y) * 0.5);
    if y < rect.bounds.y || y + label_view.cell_size.y > rect.bounds.w { return; }
    let room = max(0.0, rect.bounds.z - 2.0 - x);
    let count = min(range.count, u32(room / label_view.cell_size.x));
    if count == 0u { return; }
    let start = reserve_cells(count);
    if start == 0xffffffffu { return; }
    for (var cell = 0u; cell < count; cell += 1u) {
        cells[start + cell] = Cell(vec2f(x + f32(cell) * label_view.cell_size.x, y),
            glyph_ids[range.offset + cell], label_view.color);
    }
}
