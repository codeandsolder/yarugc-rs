# Reading widget properties

<!-- Copyright 2024 the Xilem Authors -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

<div class="rustdoc-hidden">

> 💡 Tip
>
> This file is intended to be read in rustdoc.
> Use `cargo doc --open --package yarugc_winit --no-deps`.

</div>

<!-- TODO - Rewrite this chapter -->

**TODO - Add screenshots - see [#501](https://github.com/linebender/xilem/issues/501)**

Throughout the previous chapters, you may have noticed that most widget methods take a `props: &PropertiesRef<'_>` or `props: &mut PropertiesMut<'_>` argument.
We haven't used these arguments so far, and you can build a robust widget set without them, but they're helpful for making your widgets more customizable and modular.


## What are properties?

In Masonry, **properties** (often abbreviated to **props**) are values of arbitrary static types stored alongside each widget.

In simpler terms, that means you can create any non-reference type (e.g. `struct RubberDuck(Color, String, Buoyancy);`), implement [`Property`] (including its default value), and associate a value of that type to any widget, including widgets of existing types (`Button`, `Checkbox`, `TextInput`, etc) or your own custom widget (`ColorRectangle`).

Code accessing the property will look like:

```rust,ignore
let ducky = props.get::<RubberDuck>(ctx.property_cache());
let RubberDuck(color, name, buoyancy) = ducky;
// ...
```

### Properties are only data

Properties are a way for widgets to store arbitrary state; they do not encode *behavior*.
For those familiar, properties are similar to the "Component" part of ECS.

In other words, adding a property to a widget will not change anything about how that widget is rendered *unless that widget has code specifically reading that property*.

Masonry's default pre-paint implementation reads common box properties such as [`Background`] and [`BorderColor`]. Custom content still needs to read any additional properties it uses.

Because arbitrary properties can be set on arbitrary widgets, that means it's perfectly possible to add an unrelated `ContentColor` property to a widget that never reads it.
This will not do anything, **not even log a warning message**.

We acknowledge that this may be a footgun in some cases, though we consider it an acceptable trade-off to keep the design simple.
We may reconsider this in the future.


### When to use properties?

<!-- TODO - Mention event handling -->
<!-- I expect that properties will be used to share the same pointer event handling code between Button, SizedBox, TextInput, etc... -->

In practice, properties should mostly be used for styling.

Properties should be defined to represent self-contained values that a widget can have, that are expected to make sense for multiple types of widgets, and where code handling those values should be shared between widgets.

Some examples:

- [`Background`]
- [`BorderColor`]
- [`BorderWidth`]
- [`Padding`]
- [`ContentColor`]

Properties should *not* be used to represent an individual widget's state. The following should *not* be properties:

- Text contents.
- Cached values.
- A checkbox's status.

<!-- TODO - Mention properties as a unit of code sharing, once we have concrete examples of that. -->


## Using properties in `ColorRectangle`

The property-based variant of our rectangle is called `PropertyRectangle`. It keeps no dedicated color field. Instead, it reads [`ContentColor`] when painting its content.

```rust,ignore
use yarugc_widgets::core::UsesProperty;
use yarugc_widgets::properties::ContentColor;
use yarugc_widgets::imaging::Painter;

impl UsesProperty<ContentColor> for PropertyRectangle {}

impl Widget for PropertyRectangle {
    // ... measurement, layout, and other required methods ...

    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        let color = props.get::<ContentColor>(ctx.property_cache()).color;
        painter.fill(ctx.content_box(), color).draw();
    }

    fn property_changed(&mut self, ctx: &mut UpdateCtx<'_>, property_type: TypeId) {
        ContentColor::prop_changed(ctx, property_type);
    }
}
```

The cache comes from the widget context. Implementing `UsesProperty` advertises the property's use, and the `property_changed` implementation requests a repaint when the value changes. The complete implementation is compiled in the tutorial's companion source and tested for repainting after a property change.

## Setting properties in `WidgetMut`

Set properties through `WidgetMut`:

```rust
use yarugc_widgets::core::WidgetMut;
use yarugc_widgets::doc::color_rectangle::PropertyRectangle;
use yarugc_widgets::properties::ContentColor;

fn set_blue(mut rectangle: WidgetMut<'_, PropertyRectangle>) {
    rectangle.insert_prop(ContentColor::new(yarugc_widgets::palette::css::BLUE));
}
```

This replaces the rectangle's `ContentColor` with blue. Because the widget reads that property and requests a repaint when it changes, its next rendered frame uses the new color.

You can set as many properties as you want.
Properties are an associative map, where types are the keys.

But setting a property to a given value doesn't change anything by default, unless your widget code specifically reads that value and does something with it.

<!-- TODO - Mention "transform" property. -->

[`Property`]: crate::core::Property
[`Background`]: crate::properties::Background
[`BorderColor`]: crate::properties::BorderColor
[`BorderWidth`]: crate::properties::BorderWidth
[`Padding`]: crate::properties::Padding
[`ContentColor`]: crate::properties::ContentColor
