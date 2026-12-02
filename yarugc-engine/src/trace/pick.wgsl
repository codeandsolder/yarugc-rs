// The same rectangle function used by rendering determines hit coverage.
// Each dispatch selects the last visible record in one block; later blocks
// overwrite earlier hits, matching the actual draw order.
struct PickParams {
    point: vec2f,
    start: u32,
    count: u32,
    epoch: vec2u,
    lane_id: u32,
    padding: u32,
}

struct Hit {
    event: Interval,
    epoch: vec2u,
    lane_id: u32,
    clock: u32,
    found: u32,
    padding: u32,
}

@group(2) @binding(0) var<uniform> pick: PickParams;
@group(2) @binding(1) var<storage, read_write> hit: Hit;

var<workgroup> winners: array<u32, 64>;

@compute @workgroup_size(64)
fn pick_interval(@builtin(local_invocation_index) worker: u32) {
    var winner = 0u;
    for (var candidate = worker; candidate < pick.count; candidate += 64u) {
        let rect = rectangle(load_interval(pick.start + candidate, 0u), 0u);
        if rect.visible && all(pick.point >= rect.bounds.xy) && all(pick.point < rect.bounds.zw) {
            winner = candidate + 1u;
        }
    }
    winners[worker] = winner;
    workgroupBarrier();
    for (var stride = 32u; stride > 0u; stride /= 2u) {
        if worker < stride {
            winners[worker] = max(winners[worker], winners[worker + stride]);
        }
        workgroupBarrier();
    }
    if worker == 0u && winners[0] != 0u {
        hit = Hit(load_interval(pick.start + winners[0] - 1u, 0u), pick.epoch, pick.lane_id, lane.clock, 1u, 0u);
    }
}
