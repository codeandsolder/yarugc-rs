struct BlockRange {
    start: u32,
    count: u32,
    destination: u32,
    group_end: u32,
    epoch: vec2u,
    lane_id: u32,
    padding: u32,
}

struct Batch {
    count: u32,
    groups: u32,
    padding: vec2u,
    blocks: array<BlockRange, 64>,
}
