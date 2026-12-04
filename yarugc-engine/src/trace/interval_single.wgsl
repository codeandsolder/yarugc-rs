@group(1) @binding(0) var<storage, read> intervals: array<Interval>;

fn load_interval(index: u32, source: u32) -> Interval {
    return intervals[index];
}
