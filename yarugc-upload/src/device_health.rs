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
    sync::{Arc, Mutex, OnceLock, PoisonError},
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
    failure: Arc<OnceLock<DeviceFailure>>,
}

struct Observer<F> {
    health: DeviceHealth,
    notify: Mutex<Option<F>>,
}

impl<F: FnOnce(&DeviceFailure)> Observer<F> {
    fn record(&self, failure: DeviceFailure) {
        if self.health.failure.set(failure).is_err() {
            return;
        }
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
            failure: Arc::new(OnceLock::new()),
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
        self.failure.get()
    }

    /// Reject new GPU work on an already failed device.
    ///
    /// # Errors
    /// Returns the original terminal failure, never a later secondary error.
    pub fn check(&self) -> Result<(), DeviceFailure> {
        self.failure().cloned().map_or(Ok(()), Err)
    }
}
