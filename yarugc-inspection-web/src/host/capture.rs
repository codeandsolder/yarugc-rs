// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Snapshot one freshly presented browser canvas without holding a host borrow.
use futures_channel::oneshot;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{future_to_promise, js_sys::Promise};
use web_sys::{Blob, HtmlCanvasElement};

use crate::browser::error;

pub(super) fn png(canvas: &HtmlCanvasElement) -> Result<Promise, JsValue> {
    let (sender, receiver) = oneshot::channel();
    let callback = Closure::once(move |blob: Option<Blob>| {
        let _ = sender.send(blob);
    });
    // toBlob snapshots at invocation; encoding completes asynchronously.
    // Keep the callback alive until the browser has delivered the result.
    canvas.to_blob(callback.as_ref().unchecked_ref())?;
    Ok(future_to_promise(async move {
        let blob = receiver
            .await
            .map_err(error)?
            .ok_or_else(|| error("Browser could not encode the captured PNG"))?;
        drop(callback);
        if blob.size() == 0.0 || blob.size() > 64.0 * 1024.0 * 1024.0 {
            return Err(error("Encoded screenshot is empty or exceeds 64 MiB"));
        }
        Ok(blob.into())
    }))
}
