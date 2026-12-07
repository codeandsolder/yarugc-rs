<div align="center">

# yarugc_widgets

Native widgets, default theme, layout containers and widget regression tests.

**A foundational framework for Rust GUI libraries**
\

</div>

<!-- We use cargo-rdme to update the README with the contents of lib.rs.
To edit the following section, update it in lib.rs, then run:
cargo rdme --workspace-project=yarugc_widgets
Full documentation at https://github.com/orium/cargo-rdme -->

<!-- Intra-doc links used in lib.rs are evaluated here.
See https://linebender.org/blog/doc-include/ for related discussion. -->

[accesskit]: https://crates.io/crates/accesskit
[imaging]: https://crates.io/crates/imaging
[parley]: https://crates.io/crates/parley
[tracing]: https://crates.io/crates/tracing

<!-- It would be nice if we could use something like ../yarugc_ui_core/README.md, etc. I don't think that would work as expected on crates.io, though -->
[yarugc_ui_core]: ../yarugc_ui_core
[yarugc_ui_testing]: ../yarugc_ui_testing
[yarugc_winit]: ../yarugc_winit

<!-- Image link used in lib.rs. -->
[to-do-screenshot]: ./screenshots/example_to_do_list_initial.png

<!-- markdownlint-disable MD053 -->
Masonry is a foundational framework for building GUI libraries in Rust.

The developers of Masonry are developing [Xilem][], a reactive UI library built on top of Masonry.
Masonry's API is geared towards creating GUI libraries; if you are creating an application, we recommend also considering Xilem.

Masonry gives you a platform-independent manager, which owns and maintains a widget tree.
It also gives you tools to inspect that widget tree at runtime, write unit tests on it, and generally have an easier time debugging and maintaining your app.

The framework is not opinionated about what your user-facing abstraction will be: you can implement immediate-mode GUI, the Elm architecture, functional reactive GUI, etc., on top of Masonry.

It *is* opinionated about its internals: things like text focus, pointer interactions and accessibility events are often handled in a centralized way.

Masonry is built on top of:

- [Imaging][imaging] (by default [Vello][vello] and [wgpu][wgpu] for 2D graphics.
- [Parley][parley] for the text stack.
- [AccessKit][accesskit] for plugging into accessibility APIs.

Masonry can be used with any windowing library which allows the window content to be rendered using `wgpu`.
There are currently two backends for using Masonry to create operating system windows:

- [Masonry Winit][yarugc_winit] for most platforms.
- `masonry_android_view` for Android. This can currently be found in the [Android View repository](https://github.com/rust-mobile/android-view),
  and is not yet generally usable.

<!-- TODO: Document that Masonry is a set of baseline widgets and properties built on Masonry core, which can also be used completely independently -->

## Example

The to-do-list example looks like this, using Masonry Winit as the backend:

```rust
use yarugc_widgets::core::{ErasedAction, NewWidget, PropertySet, Widget, WidgetId, WidgetTag};
use yarugc_widgets::dpi::LogicalSize;
use yarugc_widgets::layout::Length;
use yarugc_widgets::peniko::color::AlphaColor;
use yarugc_widgets::properties::Padding;
use yarugc_widgets::theme::default_property_set;
use yarugc_widgets::widgets::{Button, ButtonPress, Flex, Label, Portal, TextAction, TextArea, TextInput};
use yarugc_winit::app::{AppDriver, DriverCtx, NewWindow, WindowId};
use yarugc_winit::winit::window::Window;

const TEXT_INPUT_TAG: WidgetTag<TextInput> = WidgetTag::named("text-input");
const LIST_TAG: WidgetTag<Flex> = WidgetTag::named("list");
const WIDGET_SPACING: Length = yarugc_widgets::layout::length!(5.0);

struct Driver {
    next_task: String,
    window_id: WindowId,
}

impl AppDriver for Driver {
    fn on_action(
        &mut self,
        window_id: WindowId,
        ctx: &mut DriverCtx<'_>,
        _widget_id: WidgetId,
        action: ErasedAction,
    ) {
        debug_assert_eq!(window_id, self.window_id, "unknown window");

        if action.is::<ButtonPress>() {
            let Some(render_root) = ctx.render_root(window_id) else { return; };

            let _ = render_root.edit_widget_with_tag(TEXT_INPUT_TAG, |mut text_input| {
                let Some(mut text_area) = TextInput::text_mut(&mut text_input) else { return; };
                TextArea::reset_text(&mut text_area, "");
            });
            let _ = render_root.edit_widget_with_tag(LIST_TAG, |mut list| {
                let child = Label::new(self.next_task.clone()).prepare();
                Flex::add_fixed(&mut list, child);
            });
        } else if action.is::<TextAction>() {
            let action = action.downcast::<TextAction>().unwrap();
            match *action {
                TextAction::Changed(new_text) => {
                    self.next_task = new_text.clone();
                }
                TextAction::Entered(_) => {}
                TextAction::Cancelled => {}
            }
        }
    }
}

/// Return initial to-do-list without items.
pub fn make_widget_tree() -> NewWidget<impl Widget> {
    let text_input = NewWidget::new(
        TextInput::new("").with_placeholder("ex: 'Do the dishes', 'File my taxes', ..."),
    )
    .with_tag(TEXT_INPUT_TAG);
    let button = NewWidget::new(Button::with_text("Add task"));

    let list = Flex::column()
        .with_fixed(
            NewWidget::new(Flex::row().with(text_input, 1.0).with_fixed(button))
                .with_props(PropertySet::new().with(Padding::all(WIDGET_SPACING))),
        )
        .with_fixed_spacer(WIDGET_SPACING);

    NewWidget::new(Portal::new(NewWidget::new(list).with_tag(LIST_TAG)))
}

fn main() {
    let window_size = LogicalSize::new(400.0, 400.0);
    let window_attributes = Window::default_attributes()
        .with_title("To-do list")
        .with_resizable(true)
        .with_min_inner_size(window_size);
    let driver = Driver {
        next_task: String::new(),
        window_id: WindowId::next(),
    };

    let event_loop = yarugc_winit::app::EventLoop::with_user_event()
        .build()
        .unwrap();
    yarugc_winit::app::run_with(
        event_loop,
        vec![
            NewWindow::new_with_id(
                driver.window_id,
                window_attributes,
                make_widget_tree().erased(),
            )
            .with_base_color(AlphaColor::from_rgb8(2, 6, 23)),
        ],
        driver,
        default_property_set(),
        yarugc_winit::app::Backend::VelloHybrid,
    )
    .unwrap();
}
```

Running this will open a window that looks like this:

![Screenshot of the to-do-list example][to-do-screenshot]

## Feature flags

The following crate [feature flags](https://doc.rust-lang.org/cargo/reference/features.html#dependency-features) are available:

- `svg`: Enables SVG image widgets. Renderer and window-system selection belongs to the host.
- `testing`: Re-exports the test harness from [Masonry Testing][yarugc_ui_testing].

## Debugging features

Masonry apps currently ship with several debugging features built in:

- A rudimentary widget inspector - toggled by the F11 key.
- A debug mode painting widget layout rectangles - toggled by the F12 key.
- Host-selected tracing via `yarugc_diagnostics` or the host’s own subscriber.

Masonry Core does not install a subscriber. Native hosts can opt into `yarugc_winit/diagnostics` or `yarugc_winit/tracy`.

[yarugc_winit]: ../yarugc_winit
[Xilem]: https://github.com/linebender/xilem/tree/main/xilem
[yarugc_ui_testing]: ../yarugc_ui_testing
[vello]: https://crates.io/crates/vello
[wgpu]: https://crates.io/crates/wgpu
<!-- markdownlint-enable MD053 -->

## Minimum supported Rust Version (MSRV)

This version of Masonry has been verified to compile with **Rust 1.96** and later.

Future versions of Masonry might increase the Rust version requirement.
It will not be treated as a breaking change and as such can even happen with small patch releases.

## Community

Discussion of Masonry development happens in the [Linebender Zulip](https://xi.zulipchat.com/), specifically the [#yarugc_widgets channel](https://xi.zulipchat.com/#narrow/stream/317477-yarugc_widgets).
All public content can be read without logging in.

Contributions are welcome by pull request.
The [Rust code of conduct] applies.

## License

Licensed under the Apache License, Version 2.0 ([LICENSE](LICENSE) or <http://www.apache.org/licenses/LICENSE-2.0>)

[Rust code of conduct]: https://www.rust-lang.org/policies/code-of-conduct
