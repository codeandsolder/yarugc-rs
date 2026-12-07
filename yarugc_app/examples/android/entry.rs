// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use winit::platform::android::EventLoopBuilderExtAndroid;
use winit::platform::android::activity::AndroidApp;
use yarugc_app::EventLoop;

// Android's activity loader requires this exact symbol. Each example cdylib
// includes exactly one copy of this module.
#[expect(
    unsafe_code,
    reason = "The Android activity ABI requires one unique unmangled entry point per cdylib."
)]
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    let mut event_loop = EventLoop::with_user_event();
    event_loop.with_android_app(app);

    if let Err(error) = super::app::run(event_loop) {
        tracing::error!(%error, "Could not start app");
    }
}
