// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Local issue bundles. Native applications supply their own capture callback;
//! browser hosts may package already-captured PNG bytes without accessing the filesystem.
use std::io;

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{Reporter, prompt};

fn report_text(application: &str, kind: &str, platform: &str, details: &str) -> String {
    format!("{application}\n{kind}\n{platform}\n{details}\n")
}

/// A captured visual report; the caller explicitly supplies the application
/// context and comments. Nothing reads the environment or uploads a report.
#[derive(Debug)]
pub struct VisualReport<'a> {
    /// Application name and version.
    pub application: &'a str,
    /// Platform description supplied by the calling host.
    pub platform: &'a str,
    /// Short description of the report.
    pub details: &'a str,
    /// User-entered comments, separate from the captured context.
    pub comments: &'a str,
    /// Application-supplied JSON object containing only report-relevant context.
    pub metadata_json: &'a str,
    /// Encoded PNG image captured before opening the comment UI.
    pub screenshot_png: &'a [u8],
}

impl VisualReport<'_> {
    /// Package a portable local report using the native report filenames and
    /// an additional metadata JSON file. The uncompressed TAR can be saved as
    /// one browser download; the screenshot stays byte-for-byte unchanged.
    ///
    /// # Errors
    /// Rejects excessive field sizes, missing or invalid PNG headers, non-object JSON, or archive errors.
    pub fn archive(&self) -> io::Result<Vec<u8>> {
        for (name, length, limit) in [
            ("application", self.application.len(), 1024),
            ("platform", self.platform.len(), 1024),
            ("details", self.details.len(), 64 * 1024),
            ("comments", self.comments.len(), 64 * 1024),
            ("metadata", self.metadata_json.len(), 8 * 1024 * 1024),
            ("screenshot", self.screenshot_png.len(), 64 * 1024 * 1024),
        ] {
            if length > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("report {name} exceeds {limit} bytes"),
                ));
            }
        }
        validate_png(self.screenshot_png)?;
        let metadata: serde_json::Value = serde_json::from_str(self.metadata_json)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        if !metadata.is_object() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "report metadata must be an object",
            ));
        }
        let text = report_text(self.application, "visual", self.platform, self.details);
        let mut archive = tar::Builder::new(Vec::new());
        for (name, bytes) in [
            ("report.txt", text.as_bytes()),
            ("comments.txt", self.comments.as_bytes()),
            ("screenshot.png", self.screenshot_png),
            ("metadata.json", self.metadata_json.as_bytes()),
        ] {
            let mut header = tar::Header::new_ustar();
            let size = u64::try_from(bytes.len()).map_err(io::Error::other)?;
            header.set_size(size);
            header.set_mode(0o600);
            header.set_mtime(0);
            header.set_cksum();
            archive.append_data(&mut header, name, bytes)?;
        }
        archive.into_inner()
    }
}

fn validate_png(bytes: &[u8]) -> io::Result<()> {
    // The encoder owns PNG integrity. Reject empty, truncated or non-PNG
    // captures at the report boundary; never rewrite or re-encode the bytes.
    let dimensions = bytes.get(16..24);
    let valid = bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
        && bytes.ends_with(b"\x00\x00\x00\x00IEND\xaeB\x60\x82")
        && dimensions.is_some_and(|size| {
            size[..4].iter().any(|byte| *byte != 0) && size[4..].iter().any(|byte| *byte != 0)
        });
    if valid {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "capture is not a complete PNG with nonzero dimensions",
        ))
    }
}
