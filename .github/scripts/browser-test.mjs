// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

// Real-time browser runner shared by DOM and WebGPU regressions. GPU promises
// must make progress on the browser's real event loop, not a virtual clock.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, join, resolve, sep } from "node:path";

export async function runBrowserTest({ directory, chromium, script, webgpu = null, timeoutMs = 120000 }) {
    if (!directory || !chromium) {
        throw new Error("Specify the wasm-bindgen output directory and Chromium executable");
    }
    const gpuArgs = webgpu === "vulkan"
        ? ["--enable-unsafe-webgpu", "--use-angle=vulkan", "--enable-features=Vulkan", "--use-vulkan=native"]
        : webgpu === "swiftshader"
            ? ["--enable-unsafe-webgpu", "--use-angle=swiftshader", "--enable-unsafe-swiftshader"]
            : webgpu === null ? ["--disable-gpu"] : null;
    if (!gpuArgs) throw new Error("Unknown WebGPU browser backend: " + webgpu);
    const root = resolve(directory);
    const profile = await mkdtemp(join(root, "chromium-"));
    const html = '<!doctype html><html><body><script type="module" src="/test.js"></script></body></html>';
    const test = [
        'const report = result => fetch("/result", {method:"POST", body: JSON.stringify(result)});',
        'window.addEventListener("error", event => { void report({error: event.message}); });',
        'window.addEventListener("unhandledrejection", event => { void report({error: String(event.reason)}); });',
        'try {',
        // Keep script-local declarations separate from the result transport.
        '  {',
        script,
        '  }',
        '  await report({passed: true});',
        '} catch (error) {',
        '  await report({error: String(error.stack ?? error)});',
        '}',
    ].join("\n");
    let complete;
    const completion = new Promise(resolve => { complete = resolve; });
    const types = new Map([
        [".js", "application/javascript"], [".mjs", "application/javascript"], [".wasm", "application/wasm"],
        [".html", "text/html"], [".css", "text/css"], [".step", "application/octet-stream"],
        [".json", "application/json"],
    ]);
    const server = createServer(async (request, response) => {
        try {
            const path = new URL(request.url, "http://localhost").pathname;
            if (request.method === "POST" && path === "/result") {
                let body = "";
                for await (const chunk of request) {
                    body += chunk;
                    if (body.length > 65536) throw new Error("Oversized browser result");
                }
                complete(JSON.parse(body));
                response.writeHead(204).end();
            } else if (request.method === "GET" && path === "/") {
                response.writeHead(200, {"Content-Type": "text/html"}).end(html);
            } else if (request.method === "GET" && path === "/test.js") {
                response.writeHead(200, {"Content-Type": "application/javascript"}).end(test);
            } else {
                const file = resolve(root, "." + decodeURIComponent(path));
                const type = types.get(extname(file));
                if (request.method !== "GET" || !type || !file.startsWith(root + sep)) {
                    response.writeHead(404).end();
                    return;
                }
                const bytes = await readFile(file);
                response.writeHead(200, {"Content-Type": type}).end(bytes);
            }
        } catch (error) {
            response.writeHead(500).end(String(error));
        }
    });
    let browser, timeout, exited;
    let diagnostics = "";
    try {
        await new Promise((resolve, reject) => {
            server.once("error", reject);
            server.listen(0, "127.0.0.1", resolve);
        });
        browser = spawn(chromium, [
            "--headless", "--disable-background-networking", "--no-first-run",
            "--no-default-browser-check", "--disable-sync", "--user-data-dir=" + profile,
            ...gpuArgs,
            "http://127.0.0.1:" + server.address().port + "/",
        ]);
        const collect = chunk => { diagnostics = (diagnostics + chunk).slice(-65536); };
        browser.stdout.on("data", collect);
        browser.stderr.on("data", collect);
        exited = new Promise(resolve => {
            browser.once("error", error => resolve({error: String(error)}));
            browser.once("close", (code, signal) => resolve({error: "Browser exited: " + (code ?? signal)}));
        });
        const deadline = new Promise(resolve => {
            timeout = setTimeout(() => resolve({error: "Browser test timed out"}), timeoutMs);
        });
        const result = await Promise.race([completion, exited, deadline]);
        assert.equal(result.passed, true, (result.error ?? "Browser test did not pass") + "\n" + diagnostics);
    } finally {
        clearTimeout(timeout);
        if (browser && exited) {
            browser.kill();
            await exited;
        }
        server.closeAllConnections();
        server.close();
        await rm(profile, {recursive: true, force: true});
    }
}
