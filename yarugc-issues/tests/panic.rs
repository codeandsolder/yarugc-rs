// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Native child-process panic report and detached comment tests.
#![cfg(unix)]
use std::{fs, io, os::unix::fs::PermissionsExt, process::Command, time::Duration};

#[test]
fn crash_comment_survives_exit() -> io::Result<()> {
    if let Some(root) = std::env::var_os("YARUGC_TEST_CHILD_ROOT") {
        yarugc_issues::Reporter::new(root, "panic test").install_panic_hook();
        panic!("intentional test failure");
    }

    let dir = std::env::temp_dir().join(format!("yarugc-panic-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let helper = dir.join("kdialog");
    fs::write(
        &helper,
        "#!/bin/sh\n/bin/sleep 0.1\necho 'changed settings'\n",
    )?;
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
    let reports = dir.join("issues");
    let child = Command::new(std::env::current_exe()?)
        .env("YARUGC_TEST_CHILD_ROOT", &reports)
        .env("DISPLAY", ":test")
        .env("PATH", &dir)
        .args(["--exact", "crash_comment_survives_exit", "--nocapture"])
        .output()?;
    assert!(!child.status.success());
    assert!(String::from_utf8_lossy(&child.stderr).contains("intentional test failure"));
    let path = fs::read_dir(reports)?
        .next()
        .ok_or_else(|| io::Error::other("missing panic report"))??
        .path();
    assert!(fs::read_to_string(path.join("report.txt"))?.contains("intentional test failure"));
    let comments = path.join("comments.txt");
    for _ in 0..100 {
        if fs::read_to_string(&comments)?.contains("changed settings") {
            return fs::remove_dir_all(dir);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("missing comment");
}
