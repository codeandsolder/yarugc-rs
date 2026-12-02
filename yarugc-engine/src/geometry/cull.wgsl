struct CullUniform {
    planes: array<vec4<f32>, 6>,
    eye: vec4<f32>,
    count: vec4<u32>,
};

@group(0) @binding(0) var<storage, read> clusters: array<Cluster>;
@group(0) @binding(1) var<storage, read> selected: array<u32>;
@group(0) @binding(2) var<storage, read_write> commands: array<DrawIndexed>;
@group(0) @binding(3) var<uniform> camera: CullUniform;

fn visible(cluster: Cluster) -> bool {
    for (var i = 0u; i < 6u; i++) {
        let plane = camera.planes[i];
        // The dot-product error grows with the absolute terms, not with
        // the potentially cancelled signed distance. Expand the sphere test
        // by that rounding bound rather than by a world-space magic distance.
        let magnitude = dot(abs(plane.xyz), abs(cluster.sphere.xyz)) + abs(plane.w) + cluster.sphere.w;
        let rounding = magnitude * 0.00000095367431640625;
        if dot(plane.xyz, cluster.sphere.xyz) + plane.w < -cluster.sphere.w - rounding {
            return false;
        }
    }
    return !cluster_backface_rejected(cluster.sphere, cluster.cone, camera.eye.xyz);
}

@compute @workgroup_size(64)
fn cull(
    @builtin(workgroup_id) group: vec3<u32>,
    @builtin(num_workgroups) dimensions: vec3<u32>,
    @builtin(local_invocation_index) lane: u32,
) {
    let group_index = group.y * dimensions.x + group.x;
    let group_count = camera.count.x / 64u + select(0u, 1u, camera.count.x % 64u != 0u);
    if group_index >= group_count {
        return;
    }
    let slot = group_index * 64u + lane;
    if slot >= camera.count.x {
        return;
    }
    let cluster = clusters[selected[slot]];
    commands[slot] = DrawIndexed(
        select(0u, cluster.indexed.y, camera.count.y == 0u || visible(cluster)),
        1u,
        cluster.indexed.x,
        0,
        0u
    );
}
