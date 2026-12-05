// Matches geometry::SurfaceVertex, a packed 64-byte GPU record.
alias Vertex = array<f32,16>;
override SIDE:u32=9u;
override POINTS:u32=SIDE*SIDE;
override STRIDE:u32=POINTS*2u;
override BOUNDARY:u32=4u*(SIDE-1u);
override SEA_LEVEL:f32=0.5;
override DRY_DEPTH:f32=0.5;
fn vec3_at(v:Vertex,at:u32)->vec3<f32>{
    return vec3<f32>(v[at],v[at+1u],v[at+2u]);
}
fn put3(v:ptr<function,Vertex>,at:u32,value:vec3<f32>){
    (*v)[at]=value.x;(*v)[at+1u]=value.y;(*v)[at+2u]=value.z;
}
fn raw_index(point:u32,water:bool)->u32{
    return point/POINTS*STRIDE+point%POINTS+select(0u,POINTS,water);
}
fn nonzero_normal(value:vec3<f32>,fallback:vec3<f32>)->vec3<f32>{
    let mag=dot(value,value);
    if mag>1e-20 {return value*inverseSqrt(mag);}
    return fallback;
}

// First pass: start with coarse/stock relative positions uploaded by host,
// consume the actual Proland field, and never read refined terrain back.
@group(0) @binding(0) var<storage,read_write> raw:array<Vertex>;
@group(0) @binding(1) var<storage,read> samples:array<TerrainSample>;
@group(0) @binding(2) var<storage,read> points:array<vec4<f32>>;
@group(0) @binding(3) var<storage,read> refine_slots:array<u32>;
@compute @workgroup_size(64)
fn refine_vertices(@builtin(global_invocation_id) id:vec3<u32>){
    if id.x>=POINTS {return;}
    let slot=refine_slots[id.y];
    let point=points[id.y*POINTS+id.x];
    let weight=point.w;
    if weight<=0.0 {return;}
    let sample=samples[slot*POINTS+id.x];
    let at=slot*STRIDE+id.x;
    var land=raw[at];
    var water=raw[at+POINTS];
    let base=vec3_at(land,0u);
    let bed=land[11u];
    let height=mix(bed,sample.bed,weight);
    let radial=point.xyz;
    put3(&land,0u,base+radial*(height-bed));
    put3(&land,6u,mix(vec3_at(land,6u),unpack4x8unorm(sample.rgb).rgb,weight));
    land[11u]=height;
    land[12u]=radial.x;land[13u]=radial.z;
    // One water grid shares land topology. Dry vertices are below the bed;
    // the zero-depth intersection is the interpolated shoreline. A river
    // flag and signed depth select the shallow-water material in fragments.
    let regional_water=select(sample.bed-DRY_DEPTH,sample.water,sample.kind!=0u);
    let stage=mix(SEA_LEVEL,regional_water,weight);
    put3(&water,0u,base+radial*(stage-bed));
    water[11u]+=radial.y*(stage-SEA_LEVEL);
    water[12u]=select(0.0,weight,sample.kind==2u);
    water[13u]=stage-height;
    raw[at]=land;
    raw[at+POINTS]=water;
}

struct Stitch {a:u32,b:u32,weight:f32,padding:u32}
@group(0) @binding(4) var<storage,read> seams:array<Stitch>;
@group(0) @binding(5) var<storage,read> anchors:array<PatchAnchor>;
@group(0) @binding(6) var<storage,read_write> vertices:array<Vertex>;
@group(0) @binding(7) var<storage,read_write> normals:array<vec4<f32>>;
@group(0) @binding(8) var<storage,read> cut_slots:array<u32>;

fn at_anchor(v:Vertex,source:u32,destination:u32)->Vertex {
    if source==destination {return v;}
    var result=v;
    let a=anchors[source];
    let b=anchors[destination];
    let delta=relative_position(a.position,b.position);
    put3(&result,0u,vec3_at(v,0u)+delta);
    return result;
}
// Same compact row-major perimeter as cut::Perimeter. Full point
// addresses remain the canonical cross-slot identity.
fn boundary_index(index:u32)->u32{
    let row=index/SIDE;
    let col=index%SIDE;
    if row==0u{return col;}
    if row==SIDE-1u{return 3u*SIDE-4u+col;}
    if col==0u||col==SIDE-1u{
        return SIDE+2u*(row-1u)+u32(col!=0u);
    }
    return 0xffffffffu;
}
fn boundary_vertex(index:u32)->u32{
    let bottom=3u*SIDE-4u;
    if index<SIDE{return index;}
    if index>=bottom{return (SIDE-1u)*SIDE+index-bottom;}
    let edge=index-SIDE;
    return (edge/2u+1u)*SIDE+(edge%2u)*(SIDE-1u);
}
fn normal_index(point:u32)->u32{
    return point/POINTS*BOUNDARY+boundary_index(point%POINTS);
}
fn stitched(job:u32,index:u32,water:bool)->Vertex{
    let slot=cut_slots[job];
    let own=raw[slot*STRIDE+index+select(0u,POINTS,water)];
    let boundary=boundary_index(index);
    if boundary==0xffffffffu{return own;}
    let seam=seams[job*BOUNDARY+boundary];
    if seam.a==slot*POINTS+index && seam.b==seam.a {return own;}
    let a=at_anchor(raw[raw_index(seam.a,water)],seam.a/POINTS,slot);
    let b=at_anchor(raw[raw_index(seam.b,water)],seam.b/POINTS,slot);
    var result=own;
    for(var i=0u;i<9u;i++){result[i]=mix(a[i],b[i],seam.weight);}
    for(var i=11u;i<14u;i++){result[i]=mix(a[i],b[i],seam.weight);}
    put3(&result,3u,nonzero_normal(vec3_at(result,3u),vec3_at(own,3u)));
    return result;
}
@compute @workgroup_size(64)
fn stitch_vertices(@builtin(global_invocation_id) id:vec3<u32>){
    if id.x>=POINTS {return;}
    let job=id.y;let index=id.x;let slot=cut_slots[job];
    let row=index/SIDE;let col=index%SIDE;
    let left=row*SIDE+max(col,1u)-1u;
    let right=row*SIDE+min(col+1u,SIDE-1u);
    let top=(max(row,1u)-1u)*SIDE+col;
    let bottom=min(row+1u,SIDE-1u)*SIDE+col;
    var land=stitched(job,index,false);
    let water=stitched(job,index,true);
    let dx=vec3_at(stitched(job,right,false),0u)-vec3_at(stitched(job,left,false),0u);
    let dy=vec3_at(stitched(job,bottom,false),0u)-vec3_at(stitched(job,top,false),0u);
    let radial=vec3_at(land,3u);
    let n=cross(dx,dy);
    let normal=nonzero_normal(select(n,-n,dot(n,radial)<0.0),radial);
    put3(&land,3u,normal);
    vertices[slot*STRIDE+index]=land;
    vertices[slot*STRIDE+index+POINTS]=water;
    let boundary=boundary_index(index);
    if boundary!=0xffffffffu{
        normals[slot*BOUNDARY+boundary]=vec4<f32>(normal,0.0);
    }
}

// Third pass: equal-direction shared border normals use a deterministic
// sum of actual displaced triangle derivatives, never coarse CPU normals.
@group(0) @binding(9) var<storage,read> groups:array<vec4<u32>>;
@compute @workgroup_size(64)
fn weld_normals(@builtin(global_invocation_id) id:vec3<u32>){
    if id.x>=BOUNDARY {return;}
    let group=groups[id.y*BOUNDARY+id.x];
    let slot=cut_slots[id.y];
    let index=slot*STRIDE+boundary_vertex(id.x);
    var sum=vec3<f32>(0.0);
    for(var i=0u;i<4u;i++){
        if group[i]!=0xffffffffu {sum+=normals[normal_index(group[i])].xyz;}
    }
    let normal=nonzero_normal(sum,normals[slot*BOUNDARY+id.x].xyz);
    vertices[index][3u]=normal.x;
    vertices[index][4u]=normal.y;
    vertices[index][5u]=normal.z;
}
