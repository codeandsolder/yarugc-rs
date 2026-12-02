// Both endpoints share the same indexed topology and high/low anchor.
// Positions and materials derive exclusively from original GPU terrain
// and retained collision samples. Intermediate geometry is produced once
// into a shared vertex/storage buffer before ground-support and rendering.
alias Vertex = array<f32,16>;
@group(0) @binding(0) var<storage,read> visual:array<Vertex>;
@group(0) @binding(1) var<storage,read> physical:array<Vertex>;
@group(0) @binding(2) var<storage,read_write> displayed:array<Vertex>;
@group(0) @binding(3) var<uniform> params:vec4<f32>;

@compute @workgroup_size(64)
fn morph(@builtin(global_invocation_id) id:vec3<u32>,
         @builtin(num_workgroups) shape:vec3<u32>){
    let index=id.y*shape.x*64u+id.x;
    if index>=arrayLength(&displayed) {return;}
    let t=params.x;
    let a=visual[index];
    let b=physical[index];
    if t<=0.0 {displayed[index]=a;return;}
    if t>=1.0 {displayed[index]=b;return;}
    var v:Vertex;
    for(var i=0u;i<16u;i++){v[i]=mix(a[i],b[i],t);}
    let n=vec3<f32>(v[3u],v[4u],v[5u]);
    let squared=dot(n,n);
    if squared>1e-20 {
        let normal=n*inverseSqrt(squared);
        v[3u]=normal.x;v[4u]=normal.y;v[5u]=normal.z;
    }
    displayed[index]=v;
}
