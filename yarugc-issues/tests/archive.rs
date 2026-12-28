// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Portable local report archive contract tests.
use std::{
    collections::BTreeMap,
    io::{self, Read},
};
use yarugc_issues::VisualReport;

const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0,
    0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0,
    239, 163, 69, 145, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[test]
fn report_archive_round_trips_bytes_comments_and_metadata() -> io::Result<()> {
    let report = VisualReport {
        application: "Recovery Lab 123",
        platform: "browser webgpu",
        details: "incorrect trim",
        comments: "Inspect surface #42\nline two",
        metadata_json: r#"{"body":42,"camera":{"yaw":1.25},"width":1,"height":1}"#,
        screenshot_png: PNG,
    };
    let bytes = report.archive()?;
    let mut archive = tar::Archive::new(bytes.as_slice());
    let mut observed = BTreeMap::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let mut content = Vec::new();
        entry.read_to_end(&mut content)?;
        observed.insert(path, content);
    }
    let expected = [
        (
            "report.txt",
            b"Recovery Lab 123\nvisual\nbrowser webgpu\nincorrect trim\n".as_slice(),
        ),
        ("comments.txt", report.comments.as_bytes()),
        ("screenshot.png", PNG),
        ("metadata.json", report.metadata_json.as_bytes()),
    ]
    .into_iter()
    .map(|(name, bytes)| (std::path::PathBuf::from(name), bytes.to_vec()))
    .collect();
    assert_eq!(observed, expected);
    Ok(())
}

#[test]
fn invalid_report_cannot_produce_a_bundle() {
    let mut report = VisualReport {
        application: "test",
        platform: "browser",
        details: "",
        comments: "comment",
        metadata_json: "{}",
        screenshot_png: &[],
    };
    assert!(report.archive().is_err(), "empty screenshot");
    report.screenshot_png = PNG;
    report.metadata_json = "[42]";
    assert!(report.archive().is_err(), "non-object metadata");
    report.metadata_json = "{broken";
    assert!(report.archive().is_err(), "malformed metadata");
}
