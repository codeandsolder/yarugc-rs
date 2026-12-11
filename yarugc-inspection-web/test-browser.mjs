// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0
import {runBrowserTest} from "../.github/scripts/browser-test.mjs";

const [directory,chromium="chromium"]=process.argv.slice(2);
await runBrowserTest({directory,chromium,webgpu:"vulkan",script:`
    const {default:init,create_viewport,InspectionControls}=await import("/yarugc_inspection_web.js");
    await init();
    const canvas=document.createElement("canvas");
    canvas.width=256;canvas.height=256;
    document.body.append(canvas);
    const controls=new InspectionControls(canvas,3);
    const viewport=await create_viewport(canvas,3);
    try {
        const stream=new Float32Array([
            -.85,0,-.55,0,1,0, -.15,0,-.55,0,1,0, -.5,0,.55,0,1,0,
             .15,0,-.55,0,1,0,  .85,0,-.55,0,1,0,  .5,0,.55,0,1,0
        ]);
        const state=new Float32Array([0,0,1,0,0]);
        const ids=new Uint32Array([31,32]);
        const assert=(condition,message)=>{if(!condition)throw Error(message);};
        const render=(active=0,view=state)=>{
            controls.set_view(active);
            controls.set_camera(view);
            controls.set_wireframe(false);
            return viewport.render(controls,canvas.width,canvas.height,1);
        };
        const pointEvent=(type,x,y,options={})=>{
            const rect=canvas.getBoundingClientRect();
            return new PointerEvent(type,{
                pointerId:1,pointerType:"mouse",isPrimary:true,
                clientX:rect.left+x*rect.width/canvas.width,
                clientY:rect.top+y*rect.height/canvas.height,
                button:0,buttons:1,...options
            });
        };
        const hit=async(x,y,panel,group,message)=>{
            const result=await viewport.pick(x,y);
            assert(result?.[0]===panel&&result?.[1]===group,message+": "+JSON.stringify(result));
        };
        viewport.set_mesh(0,stream,ids,64);
        assert(await viewport.pick(64,153)===undefined,"unpresented mesh cannot be picked");
        render();
        // Device-independent controls use the exact camera projection even
        // before any frame is acquired or a device is available.
        const cpuControls=new InspectionControls(canvas,3);
        cpuControls.set_camera(new Float32Array([0,0,2,0,0]));
        assert(Math.abs(cpuControls.projected_extent(1200,600)-400)<.001,"comparison projection");
        cpuControls.set_view(2);
        assert(Math.abs(cpuControls.projected_extent(1200,600)-600)<.001,"single panel projection");
        cpuControls.free();

        // The real DOM pointer stream reaches the same navigation reducer
        // as a native host. A click is a GPU pick without moving the camera.
        const original=Array.from(controls.camera_state());
        viewport.pointer(controls,pointEvent("pointerdown",64,153));
        assert(controls.dragging(),"pointer did not capture camera");
        viewport.pointer(controls,pointEvent("pointermove",65,154,{button:-1}));
        const click=await viewport.pointer(controls,pointEvent("pointerup",64,153,{buttons:0}));
        assert(click?.[0]===0&&click?.[1]===31,"click did not pick the displayed triangle");
        assert(JSON.stringify(Array.from(controls.camera_state()))===JSON.stringify(original),"click moved camera");
        viewport.pointer(controls,pointEvent("pointerdown",64,153));
        viewport.pointer(controls,pointEvent("pointermove",90,153,{button:-1}));
        viewport.pointer(controls,pointEvent("pointermove",64,153,{button:-1}));
        const drag=viewport.pointer(controls,pointEvent("pointerup",64,153,{buttons:0}));
        assert(drag===undefined&&!controls.dragging(),"orbit returning to origin became a click");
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
        viewport.pointer(controls,pointEvent("pointerdown",64,153));
        assert(controls.dragging(),"original mesh did not capture contact");
        viewport.set_mesh(0,stream,new Uint32Array([32,31]),64);
        viewport.render(controls,canvas.width,canvas.height,1);
        assert(!controls.dragging(),"replacement frame did not cancel captured contact");
        assert(viewport.pointer(controls,pointEvent("pointerup",64,153,{buttons:0}))===undefined,"held contact survived model replacement");
        viewport.select(0,new Uint32Array([32]));
        controls.set_view(0);
        controls.set_camera(state);
        controls.set_wireframe(true);
        viewport.render(controls,256,256,1);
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
        viewport.set_settings_open(controls,true);
        render(2);
        assert(await modalPick===undefined,"opening settings did not cancel pending pick");
        assert(await viewport.pick(64,153)===undefined,"settings modal allowed a scene pick");
        const beforeModal=Array.from(controls.camera_state());
        viewport.pointer(controls,pointEvent("pointerdown",1,1));
        viewport.pointer(controls,pointEvent("pointermove",40,40,{button:-1}));
        viewport.pointer(controls,pointEvent("pointerup",40,40,{buttons:0}));
        const rect=canvas.getBoundingClientRect();
        viewport.wheel(controls,new WheelEvent("wheel",{clientX:rect.left+1,clientY:rect.top+1,deltaY:-100}));
        assert(JSON.stringify(Array.from(controls.camera_state()))===JSON.stringify(beforeModal),"modal leaked camera navigation");
        // Real DOM keyboard events retain repeat and composition semantics.
        const key=(code,options={})=>new KeyboardEvent("keydown",{code,key:code==="Escape"?"Escape":"w",...options});
        assert(viewport.keyboard(controls,key("KeyW"))===undefined,"modal leaked a shortcut");
        viewport.keyboard(controls,key("Escape",{repeat:true}));
        viewport.keyboard(controls,key("Escape",{isComposing:true}));
        assert(viewport.settings_open(),"repeat or composition dismissed the modal");
        viewport.keyboard(controls,key("Escape"));
        assert(!viewport.settings_open(),"ordinary Escape failed to dismiss modal");
        assert(viewport.keyboard(controls,key("KeyW"))==="wire","closed modal intercepted a shortcut");
        // A modal transition is not published until a new frame is submitted.
        viewport.pointer(controls,pointEvent("pointerdown",64,153));
        assert(viewport.pointer(controls,pointEvent("pointerup",64,153,{buttons:0}))===undefined,"modal dismissal clicked through stale geometry");
        render(2);
        await hit(64,153,2,33,"closing settings restored scene picking");
        const orientationPick=viewport.pick(64,153);
        const rotated=new Float32Array([-1,0,0,0,-1,0,0,0,1]);
        viewport.set_orientation(controls,rotated);
        assert(await orientationPick===undefined,"orientation change leaked stale pick");
        render(2);
        await hit(192,153,2,33,"shared model orientation rotates the selected triangle");
        controls.fit();
        controls.set_camera(state);
        viewport.render(controls,canvas.width,canvas.height,1);
        await hit(192,153,2,33,"fitting the camera preserves model orientation");
        viewport.set_orientation(controls,new Float32Array([1,0,0,0,1,0,0,0,1]));
        render(2);
        const oldFramePick=viewport.pick(64,153);
        viewport.render(controls,0,0,1);
        assert(await oldFramePick===undefined,"empty frame did not supersede pick");
        const saved=JSON.parse(viewport.take_settings_update());
        saved.graphics.reconstruction="TemporalAa";
        saved.graphics.samples=1;
        saved.graphics.scale_percent=100;
        const temporalCanvas=document.createElement("canvas");
        temporalCanvas.width=256;temporalCanvas.height=256;
        document.body.append(temporalCanvas);
        const temporalControls=new InspectionControls(temporalCanvas,1);
        temporalControls.set_camera(state);
        const temporalViewport=await create_viewport(temporalCanvas,1,JSON.stringify(saved));
        try {
            assert(JSON.parse(temporalViewport.take_settings_update()).graphics.reconstruction==="TemporalAa","temporal mode unavailable on regression adapter");
            temporalViewport.set_mesh(0,stream,ids,64);
            assert(temporalViewport.render(temporalControls,256,256,1),"temporal history did not settle");
            const pending=temporalViewport.pick(64,153);
            temporalViewport.render(temporalControls,256,256,1);
            assert((await pending)?.[1]===31,"temporal jitter invalidated an unchanged geometry pick");
            assert((await temporalViewport.pick(192,153))?.[1]===32,"temporal color pipeline broke ID picking");
        }finally{temporalViewport.free();temporalControls.free();}
    }finally{viewport.free();controls.free();}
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
            const faultControls=new InspectionControls(faultCanvas,1);
            try{
                // Exercise a late subscriber after a real device loss as well
                // as the ordinary subscription before an uncaptured error.
                if(loss){device.destroy();await device.lost;}
                const notification=faultViewport.wait_for_gpu_failure();
                let duplicate=false;
                try{faultViewport.wait_for_gpu_failure();}catch{duplicate=true;}
                if(!duplicate)throw Error("GPU failure observer accepted a second subscriber");
                if(!loss){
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
                // Failed devices cannot publish frames or start new picks.
                for(const operation of [
                    ()=>faultViewport.render(faultControls,256,256,1),
                    ()=>faultViewport.pick(64,153),
                    ()=>faultViewport.set_mesh(0,new Float32Array(),new Uint32Array(),0)
                ]){
                    let rejected=false;
                    try{operation();}catch(failure){rejected=String(failure)===message;}
                    if(!rejected)throw Error("GPU work did not reject with the original terminal diagnostic");
                }
                if(!loss){device.destroy();await device.lost;}
                let retained=false;
                try{faultViewport.render(faultControls,256,256,1);}catch(failure){retained=String(failure)===message;}
                if(!retained)throw Error("subsequent device loss replaced the first terminal diagnostic");
            }finally{faultViewport.free();faultControls.free();faultCanvas.remove();}
        }
    }finally{GPUAdapter.prototype.requestDevice=requestDevice;}
`});
console.log("Inspection viewport: GPU ID/depth picking, stale-query cancellation, triangle group replacement and wireframe picking passed");
