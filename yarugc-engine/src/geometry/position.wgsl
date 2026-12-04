// Floating-origin representation shared by rendering and compute.
struct SplitPosition {
    high:vec4<f32>,
    low:vec4<f32>,
}
fn relative_position(position:SplitPosition, reference:SplitPosition)->vec3<f32>{
    return (position.high.xyz-reference.high.xyz)+(position.low.xyz-reference.low.xyz);
}
struct TexturePhase {
    cell:vec2<i32>,
    fraction:vec2<f32>,
}
