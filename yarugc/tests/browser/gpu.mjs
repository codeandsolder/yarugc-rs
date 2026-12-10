// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

import { runBrowserTest } from "../../../.github/scripts/browser-test.mjs";

const [directory, chromium] = process.argv.slice(2);
await runBrowserTest({
    directory, chromium, webgpu: "swiftshader",
    script: [
        'const {default: init, exercise_gpu, exercise_dom_input} = await import("/browser_gpu.js");',
        'await init();',
        'const inputCanvas = document.createElement("canvas");',
        'inputCanvas.width = 300; inputCanvas.height = 200;',
        'inputCanvas.style.cssText = "position:absolute;left:10.25px;top:20.5px;width:200px;height:100px";',
        'document.body.appendChild(inputCanvas);',
        'const point = {clientX:30,clientY:41,button:0,buttons:1,isPrimary:true};',
        'const p = (type,options) => new PointerEvent(type,{...point,...options});',
        'const pen = {pointerId:8,pointerType:"pen",width:3,height:5,pressure:.75,shiftKey:true};',
        'const mouse = {pointerId:1,pointerType:"mouse"};',
        'exercise_dom_input(inputCanvas, [',
        '  p("pointerdown",pen),',
        '  p("pointerdown",{pointerId:9,pointerType:"touch"}),',
        '  p("pointercancel",{pointerId:9,pointerType:"touch",buttons:0}),',
        '  p("pointermove",{...pen,button:-1}),',
        '  p("pointerup",{...pen,buttons:0,pressure:0}),',
        '  p("pointerdown",mouse),',
        '  p("pointermove",{...mouse,button:2,buttons:3}),',
        '  p("pointermove",{...mouse,button:2,buttons:1}),',
        '  p("pointerup",{...mouse,buttons:0}),',
        '  p("pointerdown",mouse),',
        '  ...[0,1,2].map(deltaMode=>new WheelEvent("wheel",{...point,deltaX:3,deltaY:-4,deltaMode})),',
        '  new KeyboardEvent("keydown",{code:"ShiftRight",key:"Shift",location:2,shiftKey:true,repeat:true,isComposing:true}),',
        '  p("pointerup",{...mouse,clientX:80,buttons:0}),',
        '  p("pointerdown",mouse),',
        '  p("pointerup",{...mouse,buttons:0}),',
        '  p("pointerdown",mouse)',
        ']);',
        'inputCanvas.remove();',
        'const canvas = document.createElement("canvas");',
        'canvas.width = 64; canvas.height = 16;',
        'document.body.appendChild(canvas);',
        'await exercise_gpu(canvas);',
        'await new Promise(resolve => requestAnimationFrame(resolve));',
    ].join("\n"),
});
console.log("Shared browser WebGPU contract passed");
