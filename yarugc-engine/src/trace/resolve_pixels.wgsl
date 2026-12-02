// All interval dispatches finish before this pass. Winner rank is relative
// to the original page order, so overlapping opaque bars keep that order.
@group(0) @binding(0) var<uniform> output_view: LabelView;
@group(0) @binding(1) var<storage, read> winners: array<u32>;
@group(0) @binding(2) var<storage, read> candidates: array<PreparedRect>;
@group(0) @binding(3) var<storage, read_write> output: array<PreparedRect>;

@compute @workgroup_size(64)
fn resolve_pixels(@builtin(workgroup_id) group: vec3u, @builtin(num_workgroups) shape: vec3u,
    @builtin(local_invocation_index) worker: u32) {
    let index = (group.y * shape.x + group.x) * 64u + worker;
    let grid = output_view.grid;
    if index >= grid.width * grid.rows { return; }
    let base = (index / grid.width) * grid.leaf_base * 2u;
    var node = grid.leaf_base + index % grid.width;
    var winner = 0u;
    while node != 0u {
        winner = max(winner, winners[base + node]);
        node >>= 1u;
    }
    if winner == 0u {
        output[index] = empty_rectangle();
        return;
    }
    let x = f32(grid.left + index % grid.width);
    let top = f32(grid.top) + f32(index / grid.width) * grid.row_height;
    let y = top + 1.0;
    let bottom = min(grid.extent.y, max(y, top + grid.row_height - 1.0));
    output[index] = project_rectangle(vec4f(x, y, x + 1.0, bottom), candidates[winner - 1u].color, grid.extent);
}
