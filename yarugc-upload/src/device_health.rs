// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Device-incarnation health shared by native and WebGPU hosts.
//!
//! WGPU has a single callback slot for each failure category. Install this
//! observer once when creating a device, then clone its health handle into
//! consumers. The observer retains the first terminal diagnostic independently
//! of the frame loop and wakes the platform exactly once.

use std::{
    fmt,
    future::{Future, poll_fn},
    pin::pin,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    task::Poll,
};

/// Whether uncaptured GPU errors are terminal for this host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UncapturedErrors {
    /// Preserve WGPU's existing uncaptured-error handler (e.g. native
    /// fail-fast validation). Device loss is still observed.
    DefaultHandler,
    /// Treat the first uncaptured error as terminal, as with device loss.
    Terminal,
}

/// Classification of an uncaptured WGPU error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    /// An allocation failed.
    OutOfMemory,
    /// Invalid GPU commands, descriptors or resources.
    Validation,
    /// Unexpected backend failure.
    Internal,
}

/// First terminal failure of one device incarnation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeviceFailure {
    /// Device loss or explicit destruction.
    Lost {
        /// WGPU's reported loss reason.
        reason: wgpu::DeviceLostReason,
        /// Backend diagnostic.
        message: String,
    },
    /// Error not intercepted by a WGPU error scope.
    Uncaptured {
        /// Error category.
        kind: ErrorKind,
        /// Backend diagnostic.
        message: String,
    },
}

impl From<wgpu::Error> for DeviceFailure {
    fn from(error: wgpu::Error) -> Self {
        let kind = match error {
            wgpu::Error::OutOfMemory { .. } => ErrorKind::OutOfMemory,
            wgpu::Error::Validation { .. } => ErrorKind::Validation,
            wgpu::Error::Internal { .. } => ErrorKind::Internal,
        };
        Self::Uncaptured {
            kind,
            message: error.to_string(),
        }
    }
}

impl DeviceFailure {
    /// Format a diagnostic with the platform's GPU backend label.
    #[must_use = "Use the diagnostic to report the terminal failure."]
    pub fn diagnostic(&self, backend: &str) -> String {
        match self {
            Self::Lost { reason, message } => {
                format!("{backend} device lost ({reason:?}): {message}")
            }
            Self::Uncaptured { kind, message } => {
                format!("Uncaptured {backend} error ({kind:?}): {message}")
            }
        }
    }
}

impl fmt::Display for DeviceFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.diagnostic("GPU"))
    }
}

impl std::error::Error for DeviceFailure {}

/// Cloneable handle to a single device incarnation's terminal failure.
///
/// It does not own the device or install callbacks when cloned. Dropping
/// one consumer cannot reset the failure or disarm another consumer.
#[derive(Clone, Debug)]
pub struct DeviceHealth {
    state: Arc<HealthState>,
}

#[derive(Debug)]
struct HealthState {
    failure: OnceLock<DeviceFailure>,
    changed: event_listener::Event,
}

struct Observer<F> {
    health: DeviceHealth,
    notify: Mutex<Option<F>>,
}

impl<F: FnOnce(&DeviceFailure)> Observer<F> {
    fn record(&self, failure: DeviceFailure) {
        if self.health.state.failure.set(failure).is_err() {
            return;
        }
        self.health.state.changed.notify(usize::MAX);
        // Release the callback lock before notifying the host; the callback
        // may synchronously trigger more GPU events or read the health state.
        let notify = self
            .notify
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let (Some(notify), Some(failure)) = (notify, self.health.failure()) {
            notify(failure);
        }
    }
}

impl DeviceHealth {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(HealthState {
                failure: OnceLock::new(),
                changed: event_listener::Event::new(),
            }),
        }
    }

    /// Install the sole observer for a newly created device. It records
    /// failure before notifying the host, even if no frame is scheduled.
    ///
    /// The caller chooses whether uncaptured errors are also terminal. The
    /// notification must not perform GPU work; wake the host event loop or
    /// resolve a channel instead. Do not retain the device in the callback.
    #[must_use = "Retain and share the health of this device incarnation."]
    pub fn observe(
        device: &wgpu::Device,
        uncaptured: UncapturedErrors,
        notify: impl FnOnce(&DeviceFailure) + Send + 'static,
    ) -> Self {
        let health = Self::new();
        let observer = Arc::new(Observer {
            health: health.clone(),
            notify: Mutex::new(Some(notify)),
        });
        let loss = Arc::clone(&observer);
        device.set_device_lost_callback(move |reason, message| {
            loss.record(DeviceFailure::Lost { reason, message });
        });
        if uncaptured == UncapturedErrors::Terminal {
            device.on_uncaptured_error(Arc::new(move |failure| {
                observer.record(failure.into());
            }));
        }
        health
    }

    /// The immutable first terminal diagnostic, if any.
    #[must_use = "Inspect the device's terminal diagnostic."]
    pub fn failure(&self) -> Option<&DeviceFailure> {
        self.state.failure.get()
    }

    /// Await GPU work until completion or the first terminal device failure.
    ///
    /// The listener is registered before checking health, so failure cannot
    /// be lost between the health check and suspension. On failure the
    /// unfinished operation is dropped, releasing its owned staging map.
    ///
    /// # Errors
    /// The original terminal diagnostic, including failure before polling.
    pub async fn guard<F: Future>(&self, work: F) -> Result<F::Output, DeviceFailure> {
        let listener = self.state.changed.listen();
        let mut listener = pin!(listener);
        let mut work = pin!(work);
        poll_fn(|cx| {
            if let Some(failure) = self.failure() {
                return Poll::Ready(Err(failure.clone()));
            }
            // Register this task before polling work; the event is one-shot.
            let _ = listener.as_mut().poll(cx);
            let result = work.as_mut().poll(cx);
            if let Some(failure) = self.failure() {
                return Poll::Ready(Err(failure.clone()));
            }
            result.map(Ok)
        })
        .await
    }

    /// Reject new GPU work on an already failed device.
    ///
    /// # Errors
    /// Returns the original terminal failure, never a later secondary error.
    pub fn check(&self) -> Result<(), DeviceFailure> {
        self.failure().cloned().map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::{pending, ready},
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Wake, Waker},
    };

    #[derive(Default)]
    struct WakeCount(AtomicUsize);
    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn failure_wakes_all_pending_work_and_rejects_late_work() {
        let health = DeviceHealth::new();
        let observer = Observer {
            health: health.clone(),
            notify: Mutex::new(Some(|_: &DeviceFailure| {})),
        };
        let wake = Arc::new(WakeCount::default());
        let waker = Waker::from(Arc::clone(&wake));
        let mut cx = Context::from_waker(&waker);
        let mut first = pin!(health.guard(pending::<()>()));
        let mut second = pin!(health.guard(pending::<()>()));
        assert!(
            first.as_mut().poll(&mut cx).is_pending(),
            "first work is unfinished"
        );
        assert!(
            second.as_mut().poll(&mut cx).is_pending(),
            "second work is unfinished"
        );
        let failure = DeviceFailure::Lost {
            reason: wgpu::DeviceLostReason::Destroyed,
            message: "test loss".into(),
        };
        observer.record(failure.clone());
        assert_eq!(
            wake.0.load(Ordering::Relaxed),
            2,
            "both suspended operations were woken"
        );
        assert_eq!(
            first.as_mut().poll(&mut cx),
            Poll::Ready(Err(failure.clone())),
            "first operation reports original diagnostic"
        );
        assert_eq!(
            second.as_mut().poll(&mut cx),
            Poll::Ready(Err(failure.clone())),
            "second operation reports original diagnostic"
        );
        let mut late = pin!(health.guard(ready(7)));
        assert_eq!(
            late.as_mut().poll(&mut cx),
            Poll::Ready(Err(failure)),
            "terminal health takes priority even over ready work"
        );
    }

    #[test]
    fn retired_work_releases_owned_resources() {
        struct Lease(Arc<AtomicUsize>);
        impl Drop for Lease {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let health = DeviceHealth::new();
        let observer = Observer {
            health: health.clone(),
            notify: Mutex::new(Some(|_: &DeviceFailure| {})),
        };
        let released = Arc::new(AtomicUsize::new(0));
        let lease = Lease(Arc::clone(&released));
        let mut work = pin!(health.guard(async move {
            pending::<()>().await;
            drop(lease);
        }));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(
            work.as_mut().poll(&mut cx).is_pending(),
            "resource held by unfinished work"
        );
        assert_eq!(
            released.load(Ordering::Relaxed),
            0,
            "resource has not retired"
        );
        observer.record(DeviceFailure::Lost {
            reason: wgpu::DeviceLostReason::Destroyed,
            message: "test loss".into(),
        });
        assert!(
            matches!(work.as_mut().poll(&mut cx), Poll::Ready(Err(_))),
            "device loss finishes pending work"
        );
        assert_eq!(
            released.load(Ordering::Relaxed),
            1,
            "unfinished work is dropped immediately on failure"
        );
    }

    #[test]
    fn healthy_work_completes_without_failure_notification() {
        let health = DeviceHealth::new();
        let mut work = pin!(health.guard(ready(7)));
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(
            work.as_mut().poll(&mut cx),
            Poll::Ready(Ok(7)),
            "healthy ready work completes"
        );
    }
}
