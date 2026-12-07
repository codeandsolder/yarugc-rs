<div align="center">

# yarugc_ui_core

Retained widget tree, properties, layout, event dispatch, accessibility and host-owned render preparation.

**Foundational headless GUI engine of Masonry**
\

</div>

<!-- We use cargo-rdme to update the README with the contents of lib.rs.
To edit the following section, update it in lib.rs, then run:
cargo rdme --workspace-project=yarugc_ui_core
Full documentation at https://github.com/orium/cargo-rdme -->

<!-- Intra-doc links used in lib.rs should be evaluated here.
See https://linebender.org/blog/doc-include/ for related discussion. -->
[ui_events]: https://crates.io/crates/ui-events
[imaging]: https://crates.io/crates/imaging
[accesskit]: https://crates.io/crates/accesskit

[core::Widget::Action]: ../yarugc_ui_core
[core::Widget]: ../yarugc_ui_core
[core::WidgetMut]: ../yarugc_ui_core
[doc::pass_system]: ../yarugc_ui_core

<!-- markdownlint-disable MD053 -->
Masonry Core provides the base GUI engine for Masonry.

Masonry's widgets are implemented in the Masonry crate, which re-exports this crate as `yarugc_widgets::core`.
Most users who wish to use Masonry for creating applications (and UI libraries) should
prefer to depend on Masonry directly (i.e. the `yarugc_widgets` crate).
[Masonry's documentation] can be found on docs.rs.

Masonry Core provides:

- [`Widget`][core::Widget], the trait for GUI widgets in Masonry.
- Event handling and bubbling, using types from [`ui-events`][ui_events] for interoperability.
- Communication between parent and child widgets for layout.
- Compositing of widget's content (to be rendered using [Imaging][imaging]).
- Creation of accessibility trees using [Accesskit][accesskit].
- APIs for widget manipulation (such as [`WidgetMut`][core::WidgetMut]).
- The [`Action`][core::Widget::Action] mechanism by which widgets send events to the application.

Details of many of these can be found in the [Pass System][doc::pass_system] article.

If you're writing a library in the Masonry ecosystem, you should depend on `yarugc_ui_core`
directly where possible (instead of depending on `yarugc_widgets`).
This will allow applications using your library to have greater compilation parallelism.
Cases where this apply include:

- Writing an alternative driver for Masonry (alike to [Masonry Winit][]).
- Writing a library containing one or more custom widget (such as a 2d mapping widget).

Masonry Core can also be used by applications wishing to not use Masonry's provided
set of widgets, so as to have more control.
This can be especially useful if you wish to exactly match the appearance of an existing library,
or enforce following a specific design guide, which Masonry's widgets may not always allow.
Masonry Core provides a useful shared set of functionality to implement alternative widget libraries.
Note that Masonry Core is currently focused primarily on the main Masonry crate itself, as we're
not aware of any projects using Masonry Core as described in this paragraph.

## Host-owned resources

The host supplies a configured Parley font context to each render root. System-font
discovery is selected by the host, not by Masonry Core. Core emits tracing events
without installing or depending on any tracing subscriber.

[Masonry's documentation]: ../yarugc_widgets
[Masonry Winit]: ../yarugc_winit
<!-- markdownlint-enable MD053 -->

## Minimum supported Rust Version (MSRV)

This version of Masonry Core has been verified to compile with **Rust 1.96** and later.

Future versions of Masonry Core might increase the Rust version requirement.
It will not be treated as a breaking change and as such can even happen with small patch releases.

## Community

Discussion of Masonry Core development happens in the [Linebender Zulip](https://xi.zulipchat.com/), specifically the [#yarugc_widgets channel](https://xi.zulipchat.com/#narrow/channel/317477-yarugc_widgets).
All public content can be read without logging in.

Contributions are welcome by pull request.
The [Rust code of conduct] applies.

## License

Licensed under the Apache License, Version 2.0 ([LICENSE] or <http://www.apache.org/licenses/LICENSE-2.0>)

[Rust code of conduct]: https://www.rust-lang.org/policies/code-of-conduct

<!-- Needs to be defined here for rustdoc's benefit -->
[LICENSE]: LICENSE
