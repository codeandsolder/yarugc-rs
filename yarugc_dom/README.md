<div align="center">

# yarugc_dom

Reactive browser DOM adapter; distinct from the WebGPU inspection renderer.

**Experimental implementation of the Xilem architecture for the Web**
\

</div>

<!-- We use cargo-rdme to update the README with the contents of lib.rs.
To edit the following section, update it in lib.rs, then run:
cargo rdme --workspace-project=yarugc_app
Full documentation at https://github.com/orium/cargo-rdme -->

<!-- Intra-doc links used in lib.rs should be evaluated here.
See https://linebender.org/blog/doc-include/ for related discussion. -->

[Xilem Core]: ../yarugc_view_core

<!-- markdownlint-disable MD053 -->
This is a prototype implementation of the Xilem architecture (through [Xilem Core][]) using DOM elements as Xilem elements (unfortunately the two concepts have the same name).

## Quickstart

The browser lifecycle example and browser integration tests exercise the DOM backend.
Run `trunk serve`, then navigate the browser to the link provided (usually <http://localhost:8080>).

### Example

A minimal example to run an application with `yarugc_dom`:

```rust
use yarugc_dom::{
    document_body,
    elements::html::{button, div, p},
    interfaces::{Element as _, HtmlDivElement},
    App,
};

fn app_logic(clicks: &mut u32) -> impl HtmlDivElement<u32> + use<> {
    div((
        button(format!("clicked {clicks} times")).on_click(|clicks: &mut u32, _event| *clicks += 1),
        (*clicks >= 5).then_some(p("Huzzah, clicked at least 5 times")),
    ))
}

pub fn main() -> Result<(), yarugc_dom::DomError> {
    let clicks = 0;
    App::new(document_body()?, clicks, app_logic)?.run();
    Ok(())
}
```

[Trunk]: https://trunk-rs.github.io/trunk
[Xilem Core]: yarugc_view_core
<!-- markdownlint-enable MD053 -->

## Precise Capturing

Throughout Xilem you will find usage of `+ use<>` in return types, which is the Rust syntax for [Precise Capturing](https://doc.rust-lang.org/stable/std/keyword.use.html#precise-capturing).
This is new syntax in the 2024 edition, and so it might be unfamiliar.
For example, take this line in the example above:

```rust
fn app_logic(clicks: &mut u32) -> impl HtmlDivElement<Edit<u32>> + use<> {
```

The precise capturing syntax in this case indicates that the returned view does not make use of the lifetime of `clicks`.
This is required because the view types in Xilem must be `'static`, but as of the 2024 edition, when `impl Trait` is used
for return types, Rust assumes that the return value will use the parameter's lifetimes.
That is a simplifying assumption for most Rust code, but this is mismatched with how Xilem works.

## Minimum supported Rust Version (MSRV)

This version of Xilem Web has been verified to compile with **Rust 1.96** and later.

Future versions of Xilem Web might increase the Rust version requirement.
It will not be treated as a breaking change and as such can even happen with small patch releases.

## Community

Discussion of Xilem Web development happens in the [Linebender Zulip](https://xi.zulipchat.com/), specifically the [#yarugc_app channel](https://xi.zulipchat.com/#narrow/stream/354396-yarugc_app).
All public content can be read without logging in.

Contributions are welcome by pull request.
The [Rust code of conduct] applies.

## License

Licensed under the Apache License, Version 2.0 ([LICENSE](LICENSE) or <http://www.apache.org/licenses/LICENSE-2.0>)

[Rust code of conduct]: https://www.rust-lang.org/policies/code-of-conduct
