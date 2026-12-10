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
    const viewport=await create_viewport(canvas,3);
    try {
        const stream=new Float32Array([
            -.85,0,-.55,0,1,0, -.15,0,-.55,0,1,0, -.5,0,.55,0,1,0,
             .15,0,-.55,0,1,0,  .85,0,-.55,0,1,0,  .5,0,.55,0,1,0
        ]);
        const state=new Float32Array([0,0,1,0,0]);
        const ids=new Uint32Array([31,32]);
        const assert=(condition,message)=>{if(!condition)throw Error(message);};
        const render=(active=0,view=state)=>viewport.render(canvas.width,canvas.height,view,false,active,1);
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
        render();
        viewport.set_mesh(0,stream,new Uint32Array([32,31]),64);
        viewport.select(0,new Uint32Array([32]));
        viewport.render(256,256,state,true,0,1);
        await hit(64,153,0,32,"replacement group identity in wireframe");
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
        const modalPick=viewport.pick(64,153);
        viewport.set_settings_open(true);
        render(2);
        assert(await modalPick===undefined,"opening settings did not cancel pending pick");
        assert(await viewport.pick(64,153)===undefined,"settings modal allowed a scene pick");
        // Real DOM keyboard events retain repeat and composition semantics.
        const key=(code,options={})=>new KeyboardEvent("keydown",{code,key:code==="Escape"?"Escape":"w",...options});
        assert(viewport.keyboard(key("KeyW"))===undefined,"modal leaked a shortcut");
        viewport.keyboard(key("Escape",{repeat:true}));
        viewport.keyboard(key("Escape",{isComposing:true}));
        assert(viewport.settings_open(),"repeat or composition dismissed the modal");
        viewport.keyboard(key("Escape"));
        assert(!viewport.settings_open(),"ordinary Escape failed to dismiss modal");
        assert(viewport.keyboard(key("KeyW"))==="wire","closed modal intercepted a shortcut");
        render(2);
        await hit(64,153,2,33,"closing settings restored scene picking");
        const oldFramePick=viewport.pick(64,153);
        viewport.render(0,0,state,false,2,1);
        assert(await oldFramePick===undefined,"empty frame did not supersede pick");
        const saved=JSON.parse(viewport.take_settings_update());
        saved.graphics.reconstruction="TemporalAa";
        saved.graphics.samples=1;
        saved.graphics.scale_percent=100;
        const temporalCanvas=document.createElement("canvas");
        temporalCanvas.width=256;temporalCanvas.height=256;
        document.body.append(temporalCanvas);
        const temporalViewport=await create_viewport(temporalCanvas,1,JSON.stringify(saved));
        try {
            assert(JSON.parse(temporalViewport.take_settings_update()).graphics.reconstruction==="TemporalAa","temporal mode unavailable on regression adapter");
            temporalViewport.set_mesh(0,stream,ids,64);
            assert(temporalViewport.render(256,256,state,false,0,1),"temporal history did not settle");
            const pending=temporalViewport.pick(64,153);
            temporalViewport.render(256,256,state,false,0,1);
            assert((await pending)?.[1]===31,"temporal jitter invalidated an unchanged geometry pick");
            assert((await temporalViewport.pick(192,153))?.[1]===32,"temporal color pipeline broke ID picking");
        }finally{temporalViewport.free();}
    }finally{viewport.free();}
    // Capture the real WebGPU devices for deterministic fault injection.
    // The observer must deliver asynchronously even with no render scheduled.
    const requestDevice=GPUAdapter.prototype.requestDevice;
    let device;
    GPUAdapter.prototype.requestDevice=async function(...args){
        device=await requestDevice.apply(this,args);return device;
    };
    try{
        for(const loss of [false,true]){
            const faultCanvas=document.createElement("canvas");
            faultCanvas.width=256;faultCanvas.height=256;
            document.body.append(faultCanvas);
            const faultViewport=await create_viewport(faultCanvas,1);
            try{
                const notification=faultViewport.wait_for_gpu_failure();
                let duplicate=false;
                try{faultViewport.wait_for_gpu_failure();}catch{duplicate=true;}
                if(!duplicate)throw Error("GPU failure observer accepted a second subscriber");
                if(loss)device.destroy();
                else {
                    const buffer=device.createBuffer({size:4,usage:GPUBufferUsage.VERTEX});
                    device.queue.writeBuffer(buffer,0,new Uint32Array([1]));
                    buffer.destroy();
                }
                const message=await Promise.race([
                    notification,
                    new Promise((_,reject)=>setTimeout(()=>reject(Error("No GPU failure notification for "+(loss?"device destruction":"validation error"))),10000))
                ]);
                if(!message.startsWith(loss?"WebGPU device lost":"Uncaptured WebGPU error")){
                    throw Error("Unexpected GPU diagnostic: "+message);
                }
            }finally{faultViewport.free();faultCanvas.remove();}
        }
    }finally{GPUAdapter.prototype.requestDevice=requestDevice;}
`});
console.log("Inspection viewport: GPU ID/depth picking, stale-query cancellation, triangle group replacement and wireframe picking passed");
