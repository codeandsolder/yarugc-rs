// Look up the already rendered pixel winner. Original rank is page-local;
// only the batch containing that rank writes a hit. Batches/pages execute in
// draw order, so a later page overwrites an earlier visible winner.
struct Point {
    pixel: vec2u,
    padding: vec2u,
}
@group(2) @binding(0) var<uniform> point: Point;
@group(2) @binding(1) var<uniform> label_view: LabelView;
@group(2) @binding(2) var<uniform> batch: Batch;
@group(2) @binding(3) var<storage, read> winners: array<u32>;
@group(2) @binding(4) var<storage, read_write> hit: Hit;

@compute @workgroup_size(1)
fn pick_pixel() {
    let grid = label_view.grid;
    let row = pixel_row(grid, point.pixel);
    if row == 0xffffffffu { return; }
    let base = row * grid.leaf_base * 2u;
    var node = grid.leaf_base + point.pixel.x - grid.left;
    var winner = 0u;
    while node != 0u {
        winner = max(winner, winners[base + node]);
        node >>= 1u;
    }
    if winner == 0u { return; }
    let rank = winner - 1u;
    if rank < batch.blocks[0].destination { return; }
    var lo = 0u;
    var hi = batch.count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2u;
        let block = batch.blocks[mid];
        if rank >= block.destination + block.count { lo = mid + 1u; }
        else { hi = mid; }
    }
    if lo >= batch.count { return; }
    let block = batch.blocks[lo];
    if rank < block.destination { return; }
    let event = load_interval(block.start + (rank - block.destination), block.source);
    hit = Hit(event, block.epoch, block.lane_id, lane.clock, 1u, 0u);
}
