// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Native local directory reports and desktop comment prompts.
use std::{
    backtrace::Backtrace,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
/// Local filesystem reporter for native applications.
pub struct Reporter {
    root: PathBuf,
    application: String,
}

impl Reporter {
    /// Create a reporter for a caller-owned report directory and application identity.
    #[must_use = "Retain the reporter to create local issue bundles."]
    pub fn new(root: impl Into<PathBuf>, application: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            application: application.into(),
        }
    }

    fn create(&self, kind: &str, details: &str) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.root)?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for index in 0..=u32::MAX {
            let path = self
                .root
                .join(format!("{kind}-{time}-{}-{index}", std::process::id()));
            match builder.create(&path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => result?,
            }
            let platform = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
            let report = super::report_text(&self.application, kind, &platform, details);
            if let Err(error) = fs::write(path.join("report.txt"), report)
                .and_then(|()| fs::File::create(path.join("comments.txt")).map(drop))
            {
                let _ = fs::remove_dir_all(&path);
                return Err(error);
            }
            return Ok(path);
        }
        Err(io::Error::other("issue report name space exhausted"))
    }

    /// Record a fatal application error returned without a panic.
    pub fn fatal(&self, details: &str) {
        match self.create("fatal", details) {
            Ok(path) => prompt(&path),
            Err(error) => log(&format!("Could not save error report: {error}")),
        }
    }

    /// Install once at startup. Preserve the application's existing panic diagnostics.
    pub fn install_panic_hook(self) {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let details = format!("{info}\n{}", Backtrace::force_capture());
            match self.create("panic", &details) {
                Ok(path) => prompt(&path),
                Err(error) => log(&format!("Could not save panic report: {error}")),
            }
            previous(info);
        }));
    }

    /// Capture a PNG before prompting, so the dialog cannot obscure the issue.
    ///
    /// # Errors
    /// Returns an error if creating the local directory or capturing the screenshot fails.
    pub fn visual(
        &self,
        details: &str,
        capture: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<PathBuf> {
        let path = self.create("visual", details)?;
        let staging = path.join("pending.png");
        if let Err(error) =
            capture(&staging).and_then(|()| fs::rename(&staging, path.join("screenshot.png")))
        {
            let _ = fs::remove_dir_all(&path);
            return Err(error);
        }
        Ok(path)
    }
}

fn log(message: &str) {
    use io::Write;
    let _ = writeln!(io::stderr(), "{message}");
}

/// The dialog writes directly to the bundle, even if the crashing parent exits.
/// Without a desktop helper the same file can be edited manually.
pub fn prompt(path: &Path) {
    let message = format!(
        "Report saved locally in {}\nWhat happened? Add reproduction steps to comments.txt.",
        path.display()
    );
    log(&message);
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    for (program, args) in [
        ("kdialog", &["--inputbox"][..]),
        ("zenity", &["--entry", "--text"][..]),
    ] {
        let Ok(file) = fs::OpenOptions::new()
            .append(true)
            .open(path.join("comments.txt"))
        else {
            return;
        };
        if let Ok(mut child) = Command::new(program)
            .args(args)
            .arg(&message)
            .stdout(file)
            .spawn()
        {
            let _ = std::thread::Builder::new().spawn(move || {
                let _ = child.wait();
            });
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_comments_and_failed_capture_cleanup() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("yarugc-test-{}", std::process::id()));
        fs::create_dir(&root)?;
        let reporter = Reporter::new(&root, "test");
        let crash = reporter.create("panic", "failure")?;
        fs::write(crash.join("comments.txt"), "after launch")?;
        let visual = reporter.visual("scene", |p| fs::write(p, b"frame"))?;
        assert_eq!(fs::read(visual.join("screenshot.png"))?, b"frame");
        assert_eq!(fs::read(crash.join("comments.txt"))?, b"after launch");
        assert!(fs::read_to_string(crash.join("report.txt"))?.contains("failure"));
        assert!(
            reporter
                .visual("bad", |_| Err(io::Error::other("GPU")))
                .is_err()
        );
        assert_eq!(fs::read_dir(&root)?.count(), 2);
        fs::remove_dir_all(root)
    }
}
