enable wgpu_binding_array;

struct IntervalBuffer {
    records: array<Interval>,
}
@group(1) @binding(0) var<storage, read> interval_buffers: binding_array<IntervalBuffer, 64>;

fn load_interval(index: u32, source: u32) -> Interval {
    return interval_buffers[source].records[index];
}
