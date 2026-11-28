// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Run the host GPU contract inside a real WebGPU browser.

#[cfg(target_arch = "wasm32")]
#[path = "../tests/support/host_contract.rs"]
mod host_contract;

/// Run the shared GPU pixel and retained-widget regressions.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub async fn exercise_gpu() {
    console_error_panic_hook::set_once();
    let instance = wgpu::Instance::default();
    let adapter = instance.request_adapter(&Default::default()).await.unwrap();
    assert_eq!(
        adapter.get_info().backend,
        wgpu::Backend::BrowserWebGpu,
        "browser regression must use WebGPU"
    );
    let (device, queue) = adapter.request_device(&Default::default()).await.unwrap();
    host_contract::exercise(&adapter, &device, &queue).await;
    host_contract::exercise_readouts(&adapter, &device, &queue).await;
}

fn main() {}
