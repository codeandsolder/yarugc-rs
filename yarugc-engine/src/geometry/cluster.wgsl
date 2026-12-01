struct Cluster {
    sphere: vec4<f32>,
    cone: vec4<f32>,
    indexed: vec4<u32>,
};

struct DrawIndexed {
    index_count: u32,
    instance_count: u32,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
};

// Reject only if every normal and every possible point in the cluster
// is back-facing. co > sin(view_angle) is equivalent to the combined
// cone and view angle being less than a right angle. Testing only the
// sine of the sum would also accept obtuse angles.
fn cluster_backface_rejected(sphere: vec4<f32>, cone: vec4<f32>, eye: vec3<f32>) -> bool {
    if cone.w <= 0.0 {
        return false;
    }
    let delta = eye - sphere.xyz;
    let distance = length(delta);
    if distance <= sphere.w || distance <= 0.0 {
        return false;
    }
    let sin_view = min(sphere.w / distance, 1.0);
    let cos_cone = min(cone.w, 1.0);
    // Eight f32 machine epsilons leave room for arithmetic and axis rounding.
    let margin = 0.00000095367431640625;
    if cos_cone <= sin_view + margin {
        return false;
    }
    let cos_view = sqrt(max(0.0, 1.0 - sin_view * sin_view));
    let sin_cone = sqrt(max(0.0, 1.0 - cos_cone * cos_cone));
    let side = sin_cone * cos_view + cos_cone * sin_view;
    return dot(cone.xyz, delta / distance) < -side - margin;
}
