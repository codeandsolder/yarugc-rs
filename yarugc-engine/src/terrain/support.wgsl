// Evaluate the *actual displayed* indexed triangles, including coarse/fine
// edge stitches and any geometry morph already written to the vertex buffer.
// No terrain height evaluator or CPU refinement participates.
struct Query {
    point:vec4<f32>, // physical support point, relative to this mesh anchor
    up:vec4<f32>,    // unit radial vector in the same coordinate basis
    range:vec4<u32>, // base vertex, first index, index count, vertex stride (words)
    destination:vec4<u32>, // x: result index in shared output
}
struct Hit {offset:f32,valid:u32,padding:vec2<u32>}
@group(0) @binding(0) var<storage,read> vertices:array<f32>;
@group(0) @binding(1) var<storage,read> indices:array<u32>;
@group(0) @binding(2) var<storage,read> queries:array<Query>;
@group(0) @binding(3) var<storage,read_write> output:array<Hit>;
var<workgroup> nearest:array<f32,64>;
const MISS:f32=-3.402823e38;

fn vertex_at(index:u32,stride:u32)->vec3<f32>{
    let at=index*stride;
    return vec3<f32>(vertices[at],vertices[at+1u],vertices[at+2u]);
}

fn intersection(q:Query,triangle:u32)->f32{
    let at=q.range.y+3u*triangle;
    let max_vertex=(arrayLength(&vertices)-3u)/q.range.w;
    let base=q.range.x;
    if base>max_vertex {return MISS;}
    let local=vec3<u32>(indices[at],indices[at+1u],indices[at+2u]);
    if any(local>vec3<u32>(max_vertex-base)) {return MISS;}
    let a=vertex_at(base+local.x,q.range.w)-q.point.xyz;
    let b=vertex_at(base+local.y,q.range.w)-q.point.xyz;
    let c=vertex_at(base+local.z,q.range.w)-q.point.xyz;
    let n=cross(b-a,c-a);
    let area2=dot(n,n);
    let d=dot(n,q.up.xyz);
    if !(area2>0.0 && abs(d)>sqrt(area2)*1e-7) {return MISS;}
    let t=dot(n,a)/d;
    let p=q.up.xyz*t;
    // Test the actual projected point against all three directed edges;
    // winding is irrelevant and edge hits are shared by both triangles.
    let tolerance=area2*4e-6;
    if dot(cross(b-a,p-a),n)< -tolerance ||
       dot(cross(c-b,p-b),n)< -tolerance ||
       dot(cross(a-c,p-c),n)< -tolerance {return MISS;}
    if !(t>MISS && t< -MISS) {return MISS;}
    return t;
}

@compute @workgroup_size(64)
fn support(@builtin(workgroup_id) group:vec3<u32>,
           @builtin(num_workgroups) shape:vec3<u32>,
           @builtin(local_invocation_index) lane:u32){
    let index=group.y*shape.x+group.x;
    if index>=arrayLength(&queries) {return;}
    let q=queries[index];
    var result=MISS;
    for(var i=lane;i<q.range.z/3u;i+=64u){
        result=max(result,intersection(q,i));
    }
    nearest[lane]=result;
    workgroupBarrier();
    for(var stride=32u;stride>0u;stride/=2u){
        if lane<stride {nearest[lane]=max(nearest[lane],nearest[lane+stride]);}
        workgroupBarrier();
    }
    if lane==0u {
        let valid=nearest[0]>MISS;
        output[q.destination.x]=Hit(select(0.0,nearest[0],valid),select(0u,1u,valid),vec2<u32>(0u));
    }
}

// Resolve the outermost valid candidate without transferring the hit list
// to the CPU. The canonical model origin stays independent of the cut.
struct PoseQuery {
    high:vec4<f32>,
    low:vec4<f32>,
    up:vec4<f32>,
    range:vec4<u32>,
}
struct VisualPose {
    high:vec4<f32>,
    low:vec4<f32>,
    correction:vec4<f32>,
}
@group(0) @binding(4) var<storage,read> poses:array<PoseQuery>;
@group(0) @binding(5) var<storage,read_write> resolved:array<VisualPose>;

@compute @workgroup_size(64)
fn resolve_poses(@builtin(global_invocation_id) id:vec3<u32>,
                 @builtin(num_workgroups) shape:vec3<u32>){
    let index=id.y*shape.x*64u+id.x;
    if index>=arrayLength(&poses) {return;}
    let p=poses[index];
    var best=MISS;
    for(var i=p.range.x;i<p.range.y;i+=1u){
        let hit=output[i];
        if hit.valid==1u {best=max(best,hit.offset);}
    }
    let valid=best>MISS;
    resolved[index]=VisualPose(p.high,p.low,
        vec4<f32>(p.up.xyz*select(0.0,best,valid),select(0.0,1.0,valid)));
}
