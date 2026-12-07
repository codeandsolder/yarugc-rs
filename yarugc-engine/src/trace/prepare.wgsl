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
@group(2) @binding(0) var<uniform> label_view: LabelView;
@group(2) @binding(1) var<storage, read> glyph_ranges: array<GlyphRange>;
@group(2) @binding(2) var<storage, read> glyph_ids: array<u32>;
@group(2) @binding(3) var<storage, read_write> cells: array<Cell>;
@group(2) @binding(4) var<storage, read_write> arguments: Arguments;
@group(2) @binding(5) var<uniform> batch: Batch;

@group(2) @binding(6) var<storage, read_write> rectangles: array<u32>;
@group(2) @binding(7) var<storage, read_write> winners: array<atomic<u32>>;

fn write_rectangle(index: u32, rect: Rectangle, depth: u32) {
    let grid = label_view.grid;
    if grid.width == 0u {
        var result = empty_rectangle();
        if rect.visible { result = project_rectangle(rect.bounds, rect.color, view.extent); }
        let offset = index * 5u;
        rectangles[offset] = bitcast<u32>(result.bounds[0]);
        rectangles[offset + 1u] = bitcast<u32>(result.bounds[1]);
        rectangles[offset + 2u] = bitcast<u32>(result.bounds[2]);
        rectangles[offset + 3u] = bitcast<u32>(result.bounds[3]);
        rectangles[offset + 4u] = result.color;
        return;
    }
    if !rect.visible { return; }
    // Pixel-center coverage is identical to targeted picking. Last original
    // record wins regardless of compute scheduling. Each page is resolved
    // independently and pages are drawn in original order.
    rectangles[index] = rect.color;
    // The grid and lanes are aligned integer pixel coordinates. Do not
    // recover a row by truncating a floating-point quotient: reciprocal
    // rounding can turn an exact row boundary into the preceding row.
    let row = (u32(lane.top) - grid.top) / u32(grid.row_height) + (depth - lane.first_depth);
    let first = u32(clamp(ceil(rect.bounds.x - 0.5) - f32(grid.left), 0.0, f32(grid.width)));
    let last = u32(clamp(ceil(rect.bounds.z - 0.5) - f32(grid.left), 0.0, f32(grid.width)));
    // The dyadic cover needs at most two nodes per level, even for
    // a full-width scope. A one-pixel interval touches one leaf.
    let base = row * grid.leaf_base * 2u;
    var left = first + grid.leaf_base;
    var right = last + grid.leaf_base;
    while left < right {
        if (left & 1u) != 0u {
            atomicMax(&winners[base + left], index + 1u);
            left += 1u;
        }
        if (right & 1u) != 0u {
            right -= 1u;
            atomicMax(&winners[base + right], index + 1u);
        }
        left >>= 1u;
        right >>= 1u;
    }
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
    let workgroup = group.y * shape.x + group.x;
    if workgroup >= batch.groups { return; }
    var lo = 0u;
    var hi = batch.count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2u;
        if workgroup < batch.blocks[mid].group_end { hi = mid; }
        else { lo = mid + 1u; }
    }
    let block = batch.blocks[lo];
    var previous = 0u;
    if lo != 0u { previous = batch.blocks[lo - 1u].group_end; }
    let candidate = (workgroup - previous) * 64u + lane_index;
    if candidate >= block.count { return; }
    let event = load_interval(block.start + candidate, lo);
    let rect = rectangle(event, lo);
    write_rectangle(block.destination + candidate, rect, event.depth);
    if !rect.visible || label_view.capacity == 0u || rect.bounds.z - rect.bounds.x < label_view.cell_size.x + 5.0 { return; }
    let scope = event.scope_id;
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
