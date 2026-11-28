// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

import { runBrowserTest } from "../../../.github/scripts/browser-test.mjs";

const [directory, chromium] = process.argv.slice(2);
await runBrowserTest({
    directory, chromium, webgpu: true,
    script: [
        'const {default: init, exercise_gpu} = await import("/browser_gpu.js");',
        'await init();',
        'await exercise_gpu();',
    ].join("\n"),
});
console.log("Shared browser WebGPU contract passed");
