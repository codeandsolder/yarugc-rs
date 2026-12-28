# Yarugc native issue reports

Create a `Reporter::new(directory, application_and_version)` and call
`reporter.clone().install_panic_hook()` once before starting workers. It chains
the previous hook and records Rust panics, including caught panics. Use
`reporter.fatal(details)` for fatal errors returned by the event loop.

For a visual issue, call `reporter.visual(details, |path| save_png(path))`
with a callback returning `std::io::Result<()>`. Call `yarugc_issues::prompt(&path)`
on the returned directory. Capture finishes before the comment dialog opens.

Each directory contains report.txt and comments.txt. Visual reports also
contain screenshot.png. The optional KDialog or Zenity process can outlive
the application. Without a helper, edit comments.txt directly. Inspect the
bundle before sharing as it may include file paths, panic data or visible UI.
No network service is involved.

## Browser visual reports

Capture the application canvas before opening a comment UI; pass its PNG bytes,
user comment, application/version, platform and explicitly chosen metadata JSON to
`VisualReport::archive()`. This returns one uncompressed TAR containing
`report.txt`, `comments.txt`, `screenshot.png`, and `metadata.json`.
Native directory reports keep their original layout. The application owns the
comment dialog and local save action: cancellation writes nothing, and capture or
archive failures must not produce a partial report. No files are read implicitly
and no network service is involved. Browser callers should supply relevant
reproduction context, never credentials, unrelated environment or filesystem paths.

Input limits: 64 MiB encoded PNG, 8 MiB metadata JSON, 64 KiB each for details
and comments, 1 KiB each for application and platform identity. Oversized or
invalid reports fail before archive construction.
