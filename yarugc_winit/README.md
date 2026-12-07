<div align="center">

# yarugc_winit

Optional native host adapter: surfaces, clipboard, accessibility and event-loop integration.

**A foundational framework for Rust GUI libraries**
\

</div>

<!-- We use cargo-rdme to update the README with the contents of lib.rs.
To edit the following section, update it in lib.rs, then run:
cargo rdme --workspace-project=yarugc_winit
Full documentation at https://github.com/orium/cargo-rdme -->

<!-- Intra-doc links used in lib.rs should be evaluated here.
See https://linebender.org/blog/doc-include/ for related discussion. -->

<!-- TODO: Standardise on docs.rs or crates.io pages here? -->

[winit]: https://crates.io/crates/winit
This is the [Winit][winit] backend for the [Masonry][] GUI framework.

See [Masonry's documentation][] for more details, examples and resources.

## Example

```rust
use yarugc_widgets::core::{ErasedAction, NewWidget, Widget, WidgetId, WidgetPod};
use yarugc_widgets::dpi::LogicalSize;
use yarugc_widgets::theme::default_property_set;
use yarugc_winit::app::{AppDriver, DriverCtx, NewWindow, WindowId};
use yarugc_winit::winit::window::Window;

struct Driver {
    // ...
}

impl AppDriver for Driver {
    fn on_action(
        &mut self,
        window_id: WindowId,
        ctx: &mut DriverCtx<'_>,
        widget_id: WidgetId,
        action: ErasedAction,
    ) {
        // ...
    }
}

fn main() {
    let main_widget = {
        // ...
    };

    let window_size = LogicalSize::new(400.0, 400.0);
    let window_attributes = Window::default_attributes()
        .with_title("My Masonry App")
        .with_resizable(true)
        .with_min_inner_size(window_size);

    let driver = Driver {
        // ...
    };
    let event_loop = yarugc_winit::app::EventLoop::with_user_event()
        .build()
        .unwrap();
    yarugc_winit::app::run_with(
        event_loop,
        vec![NewWindow::new(
            window_attributes,
            NewWidget::new(main_widget).erased(),
        )],
        driver,
        default_property_set(),
        yarugc_winit::app::Backend::VelloHybrid,
    )
    .unwrap();
}
```

(See the Masonry documentation for more detailed examples.)

[Masonry's documentation]: ../yarugc_widgets
[Masonry]: ../yarugc_widgets
## Minimum supported Rust Version (MSRV)

This version of Masonry Winit has been verified to compile with **Rust 1.96** and later.

Future versions of Masonry Winit might increase the Rust version requirement.
It will not be treated as a breaking change and as such can even happen with small patch releases.

## Community

Discussion of Masonry Winit development happens in the [Linebender Zulip](https://xi.zulipchat.com/), specifically the [#yarugc_widgets channel](https://xi.zulipchat.com/#narrow/stream/317477-yarugc_widgets).
All public content can be read without logging in.

Contributions are welcome by pull request.
The [Rust code of conduct] applies.

## License

Licensed under the Apache License, Version 2.0 ([LICENSE](LICENSE) or <http://www.apache.org/licenses/LICENSE-2.0>)

[Rust code of conduct]: https://www.rust-lang.org/policies/code-of-conduct
