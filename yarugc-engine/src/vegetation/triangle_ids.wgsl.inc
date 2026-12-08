// Exact diagnostic-only fragment entries, sharing source alpha rejection.
@fragment
fn mesh_ids_fs(input: MeshOutput, @builtin(primitive_index) primitive:u32) -> @location(0) vec4<u32> {
    let alpha = textureSample(source_texture, source_sampler, input.uv).a * input.color.a;
    if camera.material.x > 0.0 && alpha < camera.material.x {discard;}
    return primitive_key(input.primitive_instance, primitive);
}
@fragment
fn module_ids_fs(input: MeshOutput, @builtin(primitive_index) primitive:u32) -> @location(0) vec4<u32> {
    let material = module_material(input);
    if material.a <= 0.0 {discard;}
    return primitive_key(input.primitive_instance, primitive);
}
@fragment
fn impostor_ids_fs(input: ImpostorOutput, @builtin(primitive_index) primitive:u32) -> @location(0) vec4<u32> {
    let alpha = angular_sample(atlas_texture,input).a * input.tint.a;
    impostor_cutout(input,alpha);
    return primitive_key(input.primitive_instance, primitive);
}
