@group(0) @binding(0) var atlas_sampler: sampler;
@group(0) @binding(1) var<storage, read> glyph_ids: array<u32>;

struct Glyph {
    origin: vec2<f32>,
    extent: vec2<f32>,
    offset: vec2<f32>,
    page: u32,
    padding: u32,
}
@group(0) @binding(2) var<storage, read> glyph_table: array<Glyph>;
// ATLAS_BINDINGS

fn sample_atlas(page: u32, texel: vec2<f32>) -> f32 {
    switch page {
        // ATLAS_CASES
        default: { return 0.0; }
    }
}

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) atlas_origin: vec2<f32>,
    @location(2) @interpolate(flat) atlas_extent: vec2<f32>,
    @location(3) @interpolate(flat) atlas_page: u32,
    @location(4) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vs(@location(0) position: vec2<f32>, @location(1) uv: vec2<f32>,
      @location(2) cell: u32, @location(3) color: vec4<f32>) -> VertexOut {
    let id = glyph_ids[cell];
    let glyph = glyph_table[id];
    if id == 0u || any(glyph.extent <= vec2<f32>(0.0)) {
        // All vertices of an empty cell are outside the viewport.
        return VertexOut(vec4(2.0, 2.0, 0.0, 1.0), vec2(0.0), vec2(0.0), vec2(0.0), 0u, color);
    }
    return VertexOut(vec4(position, 0.0, 1.0), uv - glyph.offset, glyph.origin, glyph.extent, glyph.page, color);
}

@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> {
    let texel = in.uv;
    if any(texel < vec2<f32>(0.0)) || any(texel >= in.atlas_extent) {
        discard;
    }
    let coverage = sample_atlas(in.atlas_page, in.atlas_origin + texel);
    let alpha = coverage * in.color.a;
    if alpha == 0.0 { discard; }
    return vec4(in.color.rgb * alpha, alpha);
}

struct RunViewport {
    scale_cell: vec4f,
    extent: vec2f,
    runs: u32,
    resident_cells: u32,
}

struct TextRun {
    bounds: vec4f,
    offset: u32,
    end: u32,
    length: u32,
    color: u32,
}

@group(1) @binding(0) var<uniform> run_view: RunViewport;
@group(1) @binding(1) var<storage, read> text_runs: array<TextRun>;
@group(1) @binding(2) var<storage, read> run_ids: array<u32>;

fn empty_cell() -> VertexOut {
    return VertexOut(vec4f(2, 2, 0, 1), vec2f(0), vec2f(0), vec2f(0), 0u, vec4f(0));
}

@vertex
fn vs_run(@builtin(vertex_index) vertex: u32, @builtin(instance_index) index: u32) -> VertexOut {
    // The host uploads one cumulative end per run, not a per-cell index.
    // Find the owning run and derive the cell position entirely on the GPU.
    var lo = 0u;
    var hi = run_view.runs;
    while lo < hi {
        let mid = lo + (hi - lo) / 2u;
        if index < text_runs[mid].end {
            hi = mid;
        } else {
            lo = mid + 1u;
        }
    }
    if lo >= run_view.runs { return empty_cell(); }
    let run = text_runs[lo];
    let cell_index = index - (run.end - run.length);
    let cell = run_view.scale_cell.zw;
    let x = ceil(run.bounds.x) + f32(cell_index) * cell.x;
    let y = floor((run.bounds.y + run.bounds.w - cell.y) * 0.5);
    let position = vec2f(x, y);
    let min_bound = vec2f(0, max(run.bounds.y, 0));
    let max_bound = min(run.bounds.zw, run_view.extent);
    if any(position < min_bound) || any(position + cell > max_bound) {
        return empty_cell();
    }
    let offset = (run.offset & 0x7fffffffu) + cell_index;
    let base = select(0u, run_view.resident_cells, (run.offset & 0x80000000u) != 0u);
    let id = run_ids[base + offset];
    if id == 0u { return empty_cell(); }
    return positioned_cell(vertex, position, id, run.color, run_view.scale_cell);
}

// Both run-based and GPU-generated glyphs use exactly the same geometry,
// atlas offset and coverage path.
fn positioned_cell(vertex: u32, position: vec2f, id: u32, color: u32, scale_cell: vec4f) -> VertexOut {
    if id == 0u || id >= arrayLength(&glyph_table) { return empty_cell(); }
    let glyph = glyph_table[id];
    let corners = array<vec2f, 6>(vec2f(0,0), vec2f(1,0), vec2f(0,1), vec2f(0,1), vec2f(1,0), vec2f(1,1));
    let local = corners[vertex] * scale_cell.zw;
    let clip = (position + local) * scale_cell.xy + vec2f(-1, 1);
    return VertexOut(vec4f(clip, 0, 1), local - glyph.offset, glyph.origin, glyph.extent, glyph.page, unpack4x8unorm(color));
}

struct GeneratedCell {
    position: vec2f,
    glyph: u32,
    color: u32,
}

// Separate group numbering is unnecessary: the entry point statically
// accesses only its own binding set. Share the existing atlas group.
@group(1) @binding(0) var<uniform> generated_view: vec4f;
@group(1) @binding(1) var<storage, read> generated_cells: array<GeneratedCell>;

@vertex
fn vs_generated(@builtin(vertex_index) vertex: u32, @builtin(instance_index) index: u32) -> VertexOut {
    let cell = generated_cells[index];
    return positioned_cell(vertex, cell.position, cell.glyph, cell.color, generated_view);
}
