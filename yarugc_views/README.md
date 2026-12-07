# yarugc_views

Reactive views backed by the retained native UI.

<div align="center">

**Masonry backend for the Xilem Rust UI framework**

<!-- TODO Add shields for crates.io and docs.rs -->
\
<!-- TODO Add shield for deps.rs -->

</div>

<!-- We use cargo-rdme to update the README with the contents of lib.rs.
To edit the following section, update it in lib.rs, then run:
cargo rdme --workspace-project=yarugc_views
Full documentation at https://github.com/orium/cargo-rdme -->

<!-- Intra-doc links used in lib.rs should be evaluated here.
See https://linebender.org/blog/doc-include/ for related discussion. -->

[Xilem Core]: ../yarugc_view_core
[Masonry]: ../yarugc_widgets

<!-- markdownlint-disable MD053 -->
An implementation of the Xilem architecture (through [Xilem Core][]) using [Masonry][] widgets as Xilem elements.

You probably shouldn't depend on this crate directly, unless you're trying to embed Xilem into a non-Winit platform.
See [Xilem][] or [Xilem Web][] instead.
Enable `async` for task and worker views using an application-owned Tokio runtime.
Enable `svg` for SVG image views; the embedding host selects its own renderer.

[Xilem Core]: yarugc_view_core
[Masonry]: yarugc_widgets
[Xilem]: https://github.com/linebender/xilem/tree/main/xilem
[Xilem Web]: https://github.com/linebender/xilem/tree/main/xilem_web
<!-- markdownlint-enable MD053 -->

## Minimum supported Rust Version (MSRV)

This version of Xilem Masonry has been verified to compile with **Rust 1.96** and later.

Future versions of Xilem Masonry might increase the Rust version requirement.
It will not be treated as a breaking change and as such can even happen with small patch releases.

## Community

Discussion of Xilem Masonry development happens in the [Linebender Zulip](https://xi.zulipchat.com/), specifically the [#yarugc_app channel](https://xi.zulipchat.com/#narrow/stream/354396-yarugc_app) or the [#yarugc_widgets channel](https://xi.zulipchat.com/#narrow/channel/317477-yarugc_widgets).
All public content can be read without logging in.

Contributions are welcome by pull request.
The [Rust code of conduct] applies.

## License

Licensed under the Apache License, Version 2.0 ([LICENSE] or <http://www.apache.org/licenses/LICENSE-2.0>)

[Rust code of conduct]: https://www.rust-lang.org/policies/code-of-conduct

<!-- Needs to be defined here for rustdoc's benefit -->
[LICENSE]: LICENSE
