struct PixelGrid {
    left: u32,
    width: u32,
    top: u32,
    rows: u32,
    extent: vec2f,
    row_height: f32,
    leaf_base: u32,
}
struct LabelView {
    cell_size: vec2f,
    capacity: u32,
    color: u32,
    range_count: u32,
    id_count: u32,
    padding: vec2u,
    grid: PixelGrid,
}
// Tightly packed 20-byte instance, also consumed as a vertex buffer.
struct PreparedRect {
    bounds: array<f32, 4>,
    color: u32,
}
fn project_rectangle(bounds: vec4f, color: u32, extent: vec2f) -> PreparedRect {
    let first = bounds.xy * vec2f(2.0, -2.0) / extent + vec2f(-1, 1);
    let last = bounds.zw * vec2f(2.0, -2.0) / extent + vec2f(-1, 1);
    return PreparedRect(array<f32, 4>(first.x, first.y, last.x, last.y), color);
}
fn empty_rectangle() -> PreparedRect {
    return PreparedRect(array<f32, 4>(2.0, 2.0, 2.0, 2.0), 0u);
}
