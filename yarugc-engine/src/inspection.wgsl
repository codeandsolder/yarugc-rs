struct View {
    x: vec4f,
    y: vec4f,
    z: vec4f,
    color: vec4f,
    pick_window: vec4f,
    previous_x: vec4f,
    previous_y: vec4f,
    previous_z: vec4f,
    jitter: vec4f,
}
@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<storage, read> selected: array<u32>;
@group(0) @binding(2) var<storage, read> triangle_groups: array<u32>;

struct Output {
    @builtin(position) position: vec4f,
    @location(0) normal: vec3f,
    @location(1) bary: vec3f,
    @location(2) @interpolate(flat) group: u32,
    @location(3) current: vec3f,
    @location(4) previous: vec3f,
}

fn clip_position(p: vec3f) -> vec4f {
    let h = vec4f(p, 1.0);
    return vec4f(dot(view.x,h),dot(view.y,h),dot(view.z,h),1.0);
}

@vertex
fn vs(@location(0) p: vec3f, @location(1) n: vec3f,
      @builtin(vertex_index) i: u32) -> Output {
    var out: Output;
    out.current = clip_position(p).xyz;
    let h = vec4f(p, 1.0);
    out.previous = vec3f(dot(view.previous_x,h), dot(view.previous_y,h), dot(view.previous_z,h));
    out.position = vec4f(out.current.xy + view.jitter.xy, out.current.z, 1.0);
    out.normal = vec3f(dot(normalize(view.x.xyz),n), dot(normalize(view.y.xyz),n), dot(normalize(view.z.xyz),n));
    out.bary = vec3f(select(0.0,1.0,i % 3u == 0u),select(0.0,1.0,i % 3u == 1u),select(0.0,1.0,i % 3u == 2u));
    out.group = triangle_groups[i / 3u];
    return out;
}

fn shade(input: Output, front: bool) -> vec4f {
    let n = normalize(select(-input.normal, input.normal, front) + vec3f(0.0,0.0,0.00001));
    let light = normalize(vec3f(-0.45,0.8,-1.0));
    let variation = f32((input.group * 2654435761u) >> 28u) / 15.0;
    var base = view.color.xyz * (0.84 + 0.22 * variation);
    let hit = (selected[input.group >> 5u] & (1u << (input.group & 31u))) != 0u;
    if hit { base = vec3f(1.0,0.58,0.16); }
    let diffuse = 0.37 + 0.63 * max(dot(n, light),0.0);
    let rim = pow(1.0 - abs(n.z),3.0) * 0.08;
    var color = base * diffuse + vec3f(rim);
    let edge = min(min(input.bary.x,input.bary.y),input.bary.z);
    let line = 1.0 - smoothstep(0.0,max(fwidth(edge)*1.25,0.000001),edge);
    if view.color.w > 0.5 { color = mix(color, base * 0.21, line * 0.88); }
    if hit { color += vec3f(0.12,0.055,0.01); }
    return vec4f(color,1.0);
}

@fragment
fn fs(input: Output, @builtin(front_facing) front: bool) -> @location(0) vec4f {
    return shade(input, front);
}

struct TemporalOutput {
    @location(0) color: vec4f,
    @location(1) motion: vec4f,
}

@fragment
fn fs_temporal(input: Output, @builtin(front_facing) front: bool) -> TemporalOutput {
    let delta = (input.previous.xy - input.current.xy) * vec2f(0.5, -0.5);
    // Orthographic normalized depth is linear; add one to avoid the invalid zero sentinel.
    let previous_depth = select(0.0, input.previous.z + 1.0,
        view.jitter.z > 0.5 && input.previous.z >= 0.0 && input.previous.z <= 1.0);
    return TemporalOutput(shade(input, front), vec4f(delta, previous_depth, input.current.z + 1.0));
}

struct PickOutput {
    @builtin(position) position: vec4f,
    @location(0) @interpolate(flat) group: u32,
}

@vertex
fn vs_pick(@location(0) p: vec3f,@builtin(vertex_index) i: u32) -> PickOutput {
    let clip = clip_position(p);
    var out: PickOutput;
    out.position = vec4f((clip.xy - view.pick_window.xy)*view.pick_window.zw,clip.zw);
    out.group = triangle_groups[i / 3u];
    return out;
}

@fragment
fn fs_pick(input: PickOutput) -> @location(0) u32 {
    return input.group;
}
