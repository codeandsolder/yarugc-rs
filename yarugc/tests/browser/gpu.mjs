// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

import { runBrowserTest } from "../../../.github/scripts/browser-test.mjs";

const [directory, chromium] = process.argv.slice(2);
await runBrowserTest({
    directory, chromium, webgpu: "swiftshader",
    script: [
        'const {default: init, exercise_gpu} = await import("/browser_gpu.js");',
        'await init();',
        'const canvas = document.createElement("canvas");',
        'canvas.width = 64; canvas.height = 16;',
        'document.body.appendChild(canvas);',
        'await exercise_gpu(canvas);',
        'await new Promise(resolve => requestAnimationFrame(resolve));',
    ].join("\n"),
});
console.log("Shared browser WebGPU contract passed");
