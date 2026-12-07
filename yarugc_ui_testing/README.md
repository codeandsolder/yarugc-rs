<div align="center">

# yarugc_ui_testing

Headless widget harness, snapshot assertions and input event simulation.

**Headless Test Harness for Masonry**
\

</div>

<!-- We use cargo-rdme to update the README with the contents of lib.rs.
To edit the following section, update it in lib.rs, then run:
cargo rdme --workspace-project=yarugc_ui_testing
Full documentation at https://github.com/orium/cargo-rdme -->

<!-- Intra-doc links used in lib.rs should be evaluated here.
See https://linebender.org/blog/doc-include/ for related discussion. -->

[oxipng]: https://crates.io/crates/oxipng

[`assert_render_snapshot`]: ../yarugc_ui_testing
[`TestHarness`]: ../yarugc_ui_testing
[Widget]: ../yarugc_ui_core

<!-- markdownlint-disable MD053 -->
Headless runner for testing [Masonry](../yarugc_widgets) applications.

The primary type from this crate is [`TestHarness`][], which creates a host for any [Widget][].
The widget can of course have children, which allows this crate to be used for testing entire applications.

The testing harness can:

- Simulate any external event which Masonry handles, including mouse movement, key presses, text input, accessibility events.
- Control the flow of time to the application (i.e. for testing animations).
- Take screenshots of the application, save these to a file, and ensure that these are up-to-date.
  See [Screenshots](#screenshots) for more details.

<!-- Masonry itself depends on Masonry Testing, so we can't use an intra-doc link here. -->
Testing in Masonry is also documented in the [Testing widgets in Masonry](../yarugc_widgets)
chapter in Masonry's book.

This crate can be accessed for applications using Masonry as `yarugc_widgets::testing`, if Masonry's `testing` feature is enabled.
For applications which are using only [Masonry Core](yarugc_ui_core), you should depend on `yarugc_ui_testing` directly.

## Screenshots

Tests using `TestHarness` can include snapshot steps by using the [`assert_render_snapshot`][] macro.
This renders the application being tested, then compares it against the png file with the given name
from the `screenshots` folder (in the package being tested, i.e. adjacent to its `Cargo.toml` file).

Masonry Testing will update the reference file when the `MASONRY_TEST_BLESS` environment variable has a value of `1`.
This can be used if the file doesn't exist, or there's an expected difference.
The screenshots are losslessly compressed (using [Oxipng][oxipng]) and limited to a small maximum file size (this
limit has an escape hatch).
This ensures that the screenshots are small enough to embed in a git repository with limited risk
of clone times growing unreasonably.
UI screenshots compress well, so we expect this to be scalable.

For repositories hosted on GitHub, this scheme also allows for including screenshots of your app or
widgets in hosted documentation, although we haven't documented this publicly yet.

Screenshots use the CPU renderer, independently of native GPU backend features.

## Examples

For examples of this crate in use

- To test applications: see the tests in Masonry's examples.
- To test widgets: see the `tests` module in each widget in Masonry.
<!-- markdownlint-enable MD053 -->

## Minimum supported Rust Version (MSRV)

This version of Masonry Testing has been verified to compile with **Rust 1.96** and later.

Future versions of Masonry Testing might increase the Rust version requirement.
It will not be treated as a breaking change and as such can even happen with small patch releases.

## Community

Discussion of Masonry Testing development happens in the [Linebender Zulip](https://xi.zulipchat.com/), specifically the [#yarugc_widgets channel](https://xi.zulipchat.com/#narrow/channel/317477-yarugc_widgets).
All public content can be read without logging in.

Contributions are welcome by pull request.
The [Rust code of conduct] applies.

## License

Licensed under the Apache License, Version 2.0 ([LICENSE](LICENSE) or <http://www.apache.org/licenses/LICENSE-2.0>)

[Rust code of conduct]: https://www.rust-lang.org/policies/code-of-conduct
