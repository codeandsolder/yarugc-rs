// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0
import {runBrowserTest} from "../.github/scripts/browser-test.mjs";

const [directory,chromium="chromium"]=process.argv.slice(2);
await runBrowserTest({directory,chromium,webgpu:"swiftshader",script:`
    const {default:init,create_viewport}=await import("/yarugc_inspection_web.js");
    await init();
    const canvas=document.createElement("canvas");
    canvas.width=256;canvas.height=256;
    document.body.append(canvas);
    const viewport=await create_viewport(canvas,3);
    try {
        const stream=new Float32Array([
            -.85,0,-.55,0,1,0, -.15,0,-.55,0,1,0, -.5,0,.55,0,1,0,
             .15,0,-.55,0,1,0,  .85,0,-.55,0,1,0,  .5,0,.55,0,1,0
        ]);
        const state=new Float32Array([0,0,1,0,0]);
        const ids=new Uint32Array([31,32]);
        const assert=(condition,message)=>{if(!condition)throw Error(message);};
        const render=(active=0,view=state)=>viewport.render(canvas.width,canvas.height,view,false,active);
        const hit=async(x,y,panel,group,message)=>{
            const result=await viewport.pick(x,y);
            assert(result?.[0]===panel&&result?.[1]===group,message+": "+JSON.stringify(result));
        };
        viewport.set_mesh(0,stream,ids,64);
        assert(await viewport.pick(64,153)===undefined,"unpresented mesh cannot be picked");
        render();
        await hit(64,153,0,31,"left triangle identity");
        await hit(192,153,0,32,"right triangle identity");
        await hit(128,128,0,0,"miss identity");
        assert(await viewport.pick(256,128)===undefined,"right edge outside");
        assert(await viewport.pick(-.01,128)===undefined,"left edge outside");
        // A pending GPU map must not keep the mutable viewport borrowed.
        const firstPick=viewport.pick(64,153);
        const latestPick=viewport.pick(192,153);
        render();
        assert(await firstPick===undefined,"superseded GPU pick escaped");
        assert((await latestPick)?.[1]===32,"latest GPU pick lost");
        const oldMeshPick=viewport.pick(64,153);
        viewport.set_mesh(0,stream,ids,64);
        assert(await oldMeshPick===undefined,"replaced mesh pick escaped");
        render();
        const priorSelection=viewport.pick(64,153);
        viewport.select(0,new Uint32Array([32]));
        assert(await priorSelection===undefined,"manual selection did not supersede pick");
        const oldCameraPick=viewport.pick(64,153);
        render(0,new Float32Array([0,0,1,.1,0]));
        assert(await oldCameraPick===undefined,"changed camera did not supersede pick");
        render();
        const layered=new Float32Array(4*18);
        for(const [index,y] of [3,-1,1,-3].entries()){
            layered.set(stream.subarray(0,18),index*18);
            for(let vertex=0;vertex<3;vertex++)layered[index*18+vertex*6+1]=y;
        }
        viewport.set_mesh(0,layered,new Uint32Array([33,34,35,36]),64);
        render();
        await hit(64,153,0,35,"depth and clip range");
        viewport.set_mesh(0,layered,new Uint32Array([36,35,34,33]),64);
        render();
        await hit(64,153,0,34,"frontmost ID independent of group numbering");
        viewport.set_mesh(0,stream,ids,64);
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
        render();
        await hit(64,153,0,32,"replacement group identity");
        const replaced=await pixels([32],true);
        assert(replaced[0][0]>replaced[0][2]&&replaced[1][2]>replaced[1][0],"replacement group shading");
        // A non-divisible framebuffer width has exact, uneven panel edges.
        canvas.width=257;
        viewport.set_mesh(1,stream,ids,64);
        viewport.set_mesh(2,stream,new Uint32Array([33,34]),64);
        render(-1);
        await hit(106,136,1,31,"middle panel triangle");
        await hit(235,136,2,34,"right panel triangle");
        await hit(84.99,128,0,0,"last pixel of first panel");
        await hit(85,128,1,0,"first pixel of second panel");
        assert(await viewport.pick(257,128)===undefined,"odd-width right edge outside");
        viewport.set_mesh(1,new Float32Array(),new Uint32Array(),0);
        render(-1);
        const emptyPick=viewport.pick(106,136);
        const currentPick=viewport.pick(235,136);
        assert(await emptyPick===undefined,"superseded empty panel pick escaped");
        assert((await currentPick)?.[1]===34,"empty panel supersession lost latest pick");
        await hit(106,136,1,0,"empty panel miss");
        render(2);
        await hit(64,153,2,33,"active panel index retained in full viewport");
        const oldFramePick=viewport.pick(64,153);
        viewport.render(0,0,state,false,2);
        assert(await oldFramePick===undefined,"empty frame did not supersede pick");
    }finally{viewport.free();}
`});
console.log("Inspection viewport: GPU ID/depth picking, stale-query cancellation, triangle group shading, replacement and wireframe passed");
