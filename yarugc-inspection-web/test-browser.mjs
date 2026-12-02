// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0
import {runBrowserTest} from "../.github/scripts/browser-test.mjs";

const [directory,chromium="chromium"]=process.argv.slice(2);
await runBrowserTest({directory,chromium,webgpu:"vulkan",script:`
    const {default:init,create_viewport}=await import("/yarugc_inspection_web.js");
    await init();
    const canvas=document.createElement("canvas");
    canvas.width=256;canvas.height=256;
    document.body.append(canvas);
    const viewport=await create_viewport(canvas,1);
    try {
        const stream=new Float32Array([
            -.85,0,-.55,0,1,0, -.15,0,-.55,0,1,0, -.5,0,.55,0,1,0,
             .15,0,-.55,0,1,0,  .85,0,-.55,0,1,0,  .5,0,.55,0,1,0
        ]);
        const state=new Float32Array([0,0,1,0,0]);
        const ids=new Uint32Array([31,32]);
        viewport.set_mesh(0,stream,ids,64);
        const assert=(condition,message)=>{if(!condition)throw Error(message);};
        assert(viewport.pick(0,1,-.5,-.2,state)===31,"left triangle identity");
        assert(viewport.pick(0,1,.5,-.2,state)===32,"right triangle identity");
        assert(viewport.pick(0,1,0,0,state)===0,"miss identity");
        const readback=document.createElement("canvas");
        readback.width=256;readback.height=256;
        const context=readback.getContext("2d",{willReadFrequently:true});
        async function pixels(selection,wire=false){
            viewport.select(0,new Uint32Array(selection));
            viewport.render(256,256,state,wire,0);
            const bitmap=await createImageBitmap(canvas);
            try{
                context.drawImage(bitmap,0,0);
                return [64,192].map(x=>Array.from(context.getImageData(x,153,1,1).data));
            }finally{bitmap.close();}
        }
        const same=(a,b)=>a.every((v,i)=>v===b[i]);
        const base=await pixels([]);
        const first=await pixels([31]);
        const second=await pixels([32]);
        const both=await pixels([31,32]);
        const cleared=await pixels([]);
        assert(base.every(p=>p[2]>p[0]),"unselected triangles must be blue: "+JSON.stringify(base));
        assert(first[0][0]>first[0][2]&&same(first[1],base[1]),"left group selection");
        assert(second[1][0]>second[1][2]&&same(second[0],base[0]),"right group selection");
        assert(same(both[0],first[0])&&same(both[1],second[1]),"combined group selection");
        assert(same(cleared[0],base[0])&&same(cleared[1],base[1]),"cleared group selection");
        viewport.set_mesh(0,stream,new Uint32Array([32,31]),64);
        assert(viewport.pick(0,1,-.5,-.2,state)===32,"replacement group identity");
        const replaced=await pixels([32],true);
        assert(replaced[0][0]>replaced[0][2]&&replaced[1][2]>replaced[1][0],"replacement group shading");
    }finally{viewport.free();}
`});
console.log("Inspection viewport: actual GPU triangle group selection, picking, replacement and wireframe passed");
