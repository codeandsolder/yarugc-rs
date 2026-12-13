// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Real Chromium regression for retained DOM lifecycle and event handling.

#![cfg(target_arch = "wasm32")]
#![expect(
    clippy::future_not_send,
    reason = "Chromium DOM and JavaScript promises are confined to the browser event loop"
)]

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};
use wasm_bindgen::{JsCast, JsValue, UnwrapThrowExt};
use wasm_bindgen_futures::JsFuture;
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};
use web_sys::js_sys::{Function, Promise};
use web_sys::{
    Element, HtmlElement, HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement,
    PointerEventInit, SvgAnimatedLength, SvgCircleElement, SvgLineElement, SvgRectElement,
};

use yarugc_dom::concurrent::memoized_await;
use yarugc_dom::elements::{custom_element, html, svg};
use yarugc_dom::interfaces::{
    Element as _, HtmlInputElement as _, HtmlSelectElement as _, HtmlTextAreaElement as _,
    SvgElement as _,
};
use yarugc_dom::modifiers::style;
use yarugc_dom::svg::StrokeStyle;
use yarugc_dom::svg::kurbo::{Cap, Circle, Join, Line, Rect};
use yarugc_dom::svg::peniko::color::palette;
use yarugc_dom::ui_events::pointer::{PointerButton, PointerButtons, PointerId};
use yarugc_dom::{
    App, DomFragment, DomView as _, PointerEvent as SharedPointerEvent, document_body,
    get_element_by_id,
};

wasm_bindgen_test_configure!(run_in_browser);

#[derive(Default)]
struct State {
    phase: usize,
    count: usize,
    request: usize,
    output: String,
    pointer_events: String,
    pointer_ids: Vec<PointerId>,
    requests: Rc<RefCell<Requests>>,
    hooks: Rc<RefCell<Vec<(&'static str, String)>>>,
}

#[derive(Default)]
struct Requests {
    resolvers: BTreeMap<usize, Function>,
    dropped: BTreeSet<usize>,
}

struct RequestGuard {
    id: usize,
    requests: Rc<RefCell<Requests>>,
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        self.requests.borrow_mut().dropped.insert(self.id);
    }
}

fn geometry_fixture(phase: usize) -> impl DomFragment<State> {
    let shift = if phase == 0 { 0.0 } else { 5.0 };
    (
        html::input(())
            .type_("checkbox")
            .checked(phase == 1)
            .checked(phase < 2)
            .id("overwritten-checked"),
        svg::svg((
            Circle::new((10.0 + shift, 20.0), 3.0 + shift).id("circle"),
            Line::new((1.0, 2.0 + shift), (3.0 + shift, 4.0))
                .stroke(
                    palette::css::BLUE,
                    if phase == 0 {
                        StrokeStyle::new(2.0)
                    } else {
                        StrokeStyle::new(4.0)
                            .with_cap(Cap::Square)
                            .with_join(Join::Miter)
                            .with_miter_limit(6.0)
                            .with_dashes(2.0, [3.0, 1.0])
                    },
                )
                .id("line"),
            Rect::new(1.0 + shift, 2.0, 2.0_f64.mul_add(shift, 6.0), 9.0).id("rect"),
        )),
    )
}

fn form_fixture(phase: usize) -> impl DomFragment<State> {
    let controlled = (phase < 2).then_some("model");
    (
        html::input(())
            .id("controlled-input")
            .value("shadowed")
            .value(controlled)
            .attr("value", "default")
            .type_("text"),
        html::input(())
            .id("uncontrolled-input")
            .attr("value", (phase < 2).then_some("default")),
        html::textarea("default")
            .id("controlled-textarea")
            .value(controlled),
        html::select((
            html::option("First").attr("value", "first"),
            (phase != 0).then(|| html::option("Second").attr("value", "second")),
        ))
        .id("controlled-select")
        .value((phase < 2).then_some("second")),
        html::select((
            html::option("First").attr("value", "first"),
            html::option("Empty").attr("value", ""),
        ))
        .id("empty-select")
        .value((phase < 2).then_some("")),
        html::input(())
            .id("controlled-range")
            .value(150)
            .attr("min", 100)
            .attr("max", 200)
            .type_("range"),
    )
}

fn record_pointer(state: &mut State, event: SharedPointerEvent) {
    use std::fmt::Write as _;
    let (kind, pointer, buttons) = match event {
        SharedPointerEvent::Down(edge) => ("D", edge.pointer, edge.state.buttons),
        SharedPointerEvent::Move(update) => ("M", update.pointer, update.current.buttons),
        SharedPointerEvent::Up(edge) => ("U", edge.pointer, edge.state.buttons),
        SharedPointerEvent::Cancel(pointer) => ("C", pointer, PointerButtons::new()),
        _ => return,
    };
    let Some(id) = pointer.pointer_id else {
        return;
    };
    let label = if let Some(index) = state.pointer_ids.iter().position(|known| *known == id) {
        index + 1
    } else {
        state.pointer_ids.push(id);
        state.pointer_ids.len()
    };
    let mask = u8::from(buttons.contains(PointerButton::Primary))
        | (u8::from(buttons.contains(PointerButton::Secondary)) << 1);
    let _ = write!(state.pointer_events, "{kind}{label}:{mask};");
}

fn lifecycle_fixture(
    phase: usize,
    hooks: Rc<RefCell<Vec<(&'static str, String)>>>,
) -> impl DomFragment<State> {
    (phase < 2).then(|| {
        html::div(())
            .attr("data-phase", phase.to_string())
            .after_build(|state: &mut State, node| {
                state
                    .hooks
                    .borrow_mut()
                    .push(("build", node.get_attribute("data-phase").unwrap_throw()));
            })
            .after_rebuild(|state: &mut State, node| {
                state
                    .hooks
                    .borrow_mut()
                    .push(("rebuild", node.get_attribute("data-phase").unwrap_throw()));
            })
            .before_teardown(move |node| {
                hooks
                    .borrow_mut()
                    .push(("teardown", node.get_attribute("data-phase").unwrap_throw()));
            })
    })
}

fn view(state: &mut State) -> impl DomFragment<State> + use<> {
    let tag = if state.phase == 0 { "button" } else { "span" };
    let event = if state.phase == 2 {
        "mousedown"
    } else {
        "click"
    };
    let classes = if state.phase == 0 {
        vec!["shared", "initial"]
    } else {
        vec!["shared"]
    };

    let requests = Rc::clone(&state.requests);
    let lifecycle = lifecycle_fixture(state.phase, Rc::clone(&state.hooks));
    yarugc_dom::core::fork(
        html::div((
            html::button("advance")
                .id("advance")
                .on_click(|state: &mut State, _| {
                    state.phase += 1;
                }),
            custom_element(tag, "target")
                .id("target")
                .class(classes)
                .class("outer")
                .style(style("color", "red"))
                .on(event, |state: &mut State, _: web_sys::Event| {
                    state.count += 1;
                }),
            html::button("reentrant")
                .id("reentrant")
                .on_click(|state: &mut State, _| {
                    state.count += 10;
                    let element = get_element_by_id("target").unwrap_throw();
                    let event = web_sys::Event::new("mousedown").unwrap_throw();
                    element.dispatch_event(&event).unwrap_throw();
                }),
            html::button("retire-event")
                .id("retire-event")
                .on_click(|state: &mut State, _| {
                    let element = get_element_by_id("target").unwrap_throw();
                    let event = web_sys::Event::new("mousedown").unwrap_throw();
                    element.dispatch_event(&event).unwrap_throw();
                    state.phase += 1;
                }),
            html::div(state.count).id("count"),
            html::div(())
                .id("cascade")
                .style(style("margin", if state.phase < 2 { "4px" } else { "8px" }))
                .style(style("margin-left", "21px")),
            html::button("request")
                .id("request")
                .on_click(|state: &mut State, _| {
                    state.request += 1;
                }),
            html::div(state.output.clone()).id("request-output"),
            geometry_fixture(state.phase),
            form_fixture(state.phase),
            lifecycle,
            custom_element(tag, "pointer")
                .id("pointer-target")
                .pointer(record_pointer),
            html::div(state.pointer_events.clone()).id("pointer-events"),
        )),
        memoized_await(
            state.request,
            move |request| {
                let requests = Rc::clone(&requests);
                let id = *request;
                let promise = Promise::new(&mut |resolve, _| {
                    requests.borrow_mut().resolvers.insert(id, resolve);
                });
                let guard = RequestGuard { id, requests };
                async move {
                    let _guard = guard;
                    JsFuture::from(promise)
                        .await
                        .unwrap_throw()
                        .as_string()
                        .unwrap_throw()
                }
            },
            |state: &mut State, output| state.output = output,
        )
        .debounce_ms(if state.request == 0 { 0 } else { 100 }),
    )
}

fn node<T: JsCast>(id: &str) -> T {
    web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(id))
        .unwrap_throw()
        .dyn_into::<T>()
        .unwrap_throw()
}

fn click(id: &str) {
    node::<HtmlElement>(id).click();
}

fn text(id: &str) -> String {
    node::<Element>(id).text_content().unwrap_or_default()
}

fn style_value(id: &str, property: &str) -> Result<String, JsValue> {
    node::<HtmlElement>(id).style().get_property_value(property)
}

async fn wait(milliseconds: i32) -> Result<(), JsValue> {
    let window = web_sys::window().ok_or("no browser window")?;
    JsFuture::from(Promise::new(&mut |resolve, reject| {
        if let Err(error) =
            window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, milliseconds)
        {
            let _ = reject.call1(&JsValue::UNDEFINED, &error);
        }
    }))
    .await?;
    Ok(())
}

async fn until(predicate: impl Fn() -> bool) -> Result<(), JsValue> {
    for _ in 0..100 {
        if predicate() {
            return Ok(());
        }
        wait(10).await?;
    }
    Err(JsValue::from_str("DOM lifecycle predicate timed out"))
}

fn send_pointer(target: &Element, kind: &str, id: i32, buttons: u16) -> Result<(), JsValue> {
    let init = PointerEventInit::new();
    init.set_pointer_id(id);
    init.set_pointer_type(if id == 11 { "pen" } else { "touch" });
    init.set_is_primary(true);
    init.set_button(match kind {
        "pointerdown" | "pointerup" => 0,
        "pointermove" if buttons == 3 => 2,
        _ => -1,
    });
    init.set_buttons(buttons);
    init.set_bubbles(true);
    init.set_cancelable(true);
    let event = web_sys::PointerEvent::new_with_event_init_dict(kind, &init)?;
    let _ = target.dispatch_event(&event)?;
    Ok(())
}

fn exercise_initial_pointer(pointer: &Element) -> Result<(), JsValue> {
    for (kind, id, buttons) in [
        ("pointerdown", 11, 1),
        ("pointermove", 11, 3),
        ("pointercancel", 11, 0),
        ("lostpointercapture", 11, 0),
        ("pointerup", 11, 0),
        ("pointerdown", 12, 1),
        ("pointerup", 12, 0),
        ("lostpointercapture", 12, 0),
        ("pointerdown", 13, 1),
    ] {
        send_pointer(pointer, kind, id, buttons)?;
    }
    assert_eq!(
        text("pointer-events"),
        "D1:1;D1:3;C1:0;D2:1;U2:0;D3:1;",
        "pointer cancellation and button mask"
    );
    Ok(())
}

async fn exercise_pointer_blur() -> Result<(), JsValue> {
    let pointer = node::<Element>("pointer-target");
    let before = text("pointer-events");
    send_pointer(&pointer, "pointerdown", 21, 1)?;
    send_pointer(&pointer, "pointerdown", 22, 1)?;
    let window = pointer
        .owner_document()
        .and_then(|document| document.default_view())
        .ok_or("no owner window")?;
    let _ = window.dispatch_event(&web_sys::Event::new("blur")?)?;
    let expected = before + "D4:1;D5:1;C4:0;C5:0;";
    until(|| text("pointer-events") == expected).await?;
    // Late browser notifications cannot deliver a second cancellation or
    // resurrect a contact whose physical lease was released by blur.
    for id in [21, 22] {
        send_pointer(&pointer, "lostpointercapture", id, 0)?;
        send_pointer(&pointer, "pointerup", id, 0)?;
        send_pointer(&pointer, "pointermove", id, 3)?;
    }
    let _ = window.dispatch_event(&web_sys::Event::new("blur")?)?;
    assert_eq!(
        text("pointer-events"),
        expected,
        "retired contacts ignore late edges and repeated blur"
    );
    send_pointer(&pointer, "pointerdown", 21, 1)?;
    send_pointer(&pointer, "pointerup", 21, 0)?;
    assert_eq!(
        text("pointer-events"),
        expected + "D4:1;U4:0;",
        "new interaction works after blur"
    );
    Ok(())
}

struct Geometry {
    circle: SvgCircleElement,
    line: SvgLineElement,
    rect: SvgRectElement,
}

fn length(actual: &SvgAnimatedLength, expected: f32, message: &str) -> Result<(), JsValue> {
    assert_eq!(
        actual.base_val().value()?.to_bits(),
        expected.to_bits(),
        "{message}"
    );
    Ok(())
}

impl Geometry {
    fn capture() -> Self {
        Self {
            circle: node("circle"),
            line: node("line"),
            rect: node("rect"),
        }
    }

    fn initial(&self) -> Result<(), JsValue> {
        length(&self.circle.r(), 3.0, "initial circle radius")?;
        length(&self.circle.cx(), 10.0, "initial circle center")?;
        length(&self.line.y1(), 2.0, "initial line y1")?;
        length(&self.line.x2(), 3.0, "initial line x2")?;
        assert_eq!(
            self.line.get_attribute("stroke-linecap").as_deref(),
            Some("round"),
            "initial cap"
        );
        assert_eq!(
            self.line.get_attribute("stroke-linejoin").as_deref(),
            Some("round"),
            "initial join"
        );
        length(&self.rect.x(), 1.0, "initial rectangle x")?;
        length(&self.rect.width(), 5.0, "initial rectangle width")
    }

    fn retained(&self) -> Result<(), JsValue> {
        assert!(
            node::<Element>("circle").is_same_node(Some(&self.circle)),
            "circle must retain identity"
        );
        assert!(
            node::<Element>("line").is_same_node(Some(&self.line)),
            "line must retain identity"
        );
        assert!(
            node::<Element>("rect").is_same_node(Some(&self.rect)),
            "rectangle must retain identity"
        );
        length(&self.circle.r(), 8.0, "retained circle radius")?;
        length(&self.circle.cx(), 15.0, "retained circle center")?;
        assert!(
            !self.circle.has_attribute("height"),
            "circle has no stale height attribute"
        );
        length(&self.line.y1(), 7.0, "retained line y1")?;
        length(&self.line.x2(), 8.0, "retained line x2")?;
        for (attr, expected) in [
            ("stroke-linecap", "square"),
            ("stroke-linejoin", "miter"),
            ("stroke-miterlimit", "6"),
            ("stroke-width", "4"),
            ("stroke-dasharray", "3 1"),
            ("stroke-dashoffset", "2"),
        ] {
            assert_eq!(
                self.line.get_attribute(attr).as_deref(),
                Some(expected),
                "retained {attr}"
            );
        }
        length(&self.rect.x(), 6.0, "retained rectangle x")?;
        length(&self.rect.width(), 10.0, "retained rectangle width")
    }
}

struct Forms {
    controlled: HtmlInputElement,
    uncontrolled: HtmlInputElement,
    textarea: HtmlTextAreaElement,
    select: HtmlSelectElement,
    empty: HtmlSelectElement,
}

impl Forms {
    fn capture() -> Self {
        Self {
            controlled: node("controlled-input"),
            uncontrolled: node("uncontrolled-input"),
            textarea: node("controlled-textarea"),
            select: node("controlled-select"),
            empty: node("empty-select"),
        }
    }

    fn initial(&self) -> Result<(), JsValue> {
        assert_eq!(self.controlled.value(), "model", "live input");
        assert_eq!(
            self.controlled.get_attribute("value").as_deref(),
            Some("default"),
            "default input attribute"
        );
        assert_eq!(self.textarea.value(), "model", "live textarea");
        assert_eq!(
            self.textarea.default_value()?,
            "default",
            "default textarea text"
        );
        assert_eq!(self.select.selected_index(), -1, "absent selection");
        assert_eq!(
            node::<HtmlInputElement>("controlled-range").value(),
            "150",
            "range initialized"
        );
        assert_eq!(
            self.empty.selected_index(),
            1,
            "empty value selects empty option"
        );
        self.empty.set_selected_index(-1);
        self.controlled.set_value("rejected");
        self.textarea.set_value("rejected");
        self.uncontrolled.set_value("user");
        Ok(())
    }

    fn after_click(&self) -> Result<(), JsValue> {
        assert_eq!(
            self.controlled.value(),
            "model",
            "controlled input rejection"
        );
        assert_eq!(
            self.textarea.value(),
            "model",
            "controlled textarea rejection"
        );
        assert_eq!(
            self.uncontrolled.value(),
            "user",
            "uncontrolled preservation"
        );
        assert_eq!(
            self.empty.selected_index(),
            1,
            "empty value restores selection"
        );
        self.controlled.focus()?;
        self.controlled.set_selection_range(1, 3)
    }

    fn after_advance(&self) -> Result<(), JsValue> {
        assert_eq!(
            self.select.value(),
            "second",
            "unchanged model resolves newly inserted option"
        );
        assert_eq!(
            self.controlled.selection_start()?,
            Some(1),
            "selection start preserved"
        );
        assert_eq!(
            self.controlled.selection_end()?,
            Some(3),
            "selection end preserved"
        );
        self.select.set_value("first");
        Ok(())
    }

    fn cleared(&self) {
        assert_eq!(
            self.controlled.value(),
            "",
            "absent controlled input clears"
        );
        assert_eq!(
            self.textarea.value(),
            "",
            "absent controlled textarea clears"
        );
        assert_eq!(self.select.selected_index(), -1, "absent selection clears");
        assert_eq!(
            self.empty.selected_index(),
            -1,
            "absent value clears even with empty option"
        );
        assert_eq!(
            self.uncontrolled.value(),
            "user",
            "attribute removal preserves dirty live value"
        );
        assert!(
            !self.uncontrolled.has_attribute("value"),
            "uncontrolled default attribute removed"
        );
    }
}

async fn replacement_and_events(
    old: &HtmlElement,
    pointer: &Element,
) -> Result<HtmlElement, JsValue> {
    let current = node::<HtmlElement>("target");
    until(|| text("pointer-events").ends_with("C3:0;")).await?;
    assert!(
        !node::<Element>("pointer-target").is_same_node(Some(pointer)),
        "pointer element replaced"
    );
    let trace = text("pointer-events");
    send_pointer(pointer, "pointerdown", 14, 1)?;
    assert_eq!(text("pointer-events"), trace, "retired listener removed");
    assert!(!current.is_same_node(Some(old)), "custom element replaced");
    assert_eq!(current.tag_name(), "SPAN", "replacement tag");
    assert_eq!(
        current.class_list().length(),
        2,
        "replacement classes count"
    );
    assert!(
        current.class_list().contains("outer") && current.class_list().contains("shared"),
        "replacement classes restored"
    );
    assert_eq!(
        current.style().get_property_value("color")?,
        "red",
        "replacement style"
    );
    old.click();
    assert_eq!(text("count"), "1", "retired DOM listener removed");
    current.click();
    assert_eq!(text("count"), "2", "replacement click listener");
    Ok(current)
}

async fn changed_event(current: &HtmlElement) -> Result<(), JsValue> {
    current.click();
    assert_eq!(
        text("count"),
        "2",
        "old event name removed on same DOM node"
    );
    assert_eq!(
        style_value("cascade", "margin-top")?,
        "8px",
        "changed shorthand"
    );
    assert_eq!(
        style_value("cascade", "margin-left")?,
        "21px",
        "later longhand retained"
    );
    let _ = current.dispatch_event(&web_sys::Event::new("mousedown")?)?;
    assert_eq!(text("count"), "3", "changed event registered");
    click("reentrant");
    until(|| text("count") == "14").await?;
    click("retire-event");
    wait(20).await?;
    assert_eq!(
        text("count"),
        "14",
        "queued event from retired registration ignored"
    );
    click("target");
    assert_eq!(text("count"), "15", "replacement event listener works");
    Ok(())
}

async fn exercise_requests(requests: &Rc<RefCell<Requests>>) -> Result<(), JsValue> {
    click("request");
    until(|| requests.borrow().dropped.contains(&0)).await?;
    let resolve = requests
        .borrow()
        .resolvers
        .get(&0)
        .cloned()
        .ok_or("obsolete resolver absent")?;
    resolve.call1(&JsValue::UNDEFINED, &JsValue::from_str("obsolete"))?;
    wait(20).await?;
    assert_eq!(
        text("request-output"),
        "",
        "obsolete future rejected during debounce"
    );
    until(|| requests.borrow().resolvers.contains_key(&1)).await?;
    let resolve = requests
        .borrow()
        .resolvers
        .get(&1)
        .cloned()
        .ok_or("current resolver absent")?;
    resolve.call1(&JsValue::UNDEFINED, &JsValue::from_str("current"))?;
    until(|| text("request-output") == "current").await
}

#[wasm_bindgen_test]
async fn browser_lifecycle() -> Result<(), JsValue> {
    let state = State::default();
    let requests = Rc::clone(&state.requests);
    let hooks = Rc::clone(&state.hooks);
    App::new(
        document_body().map_err(|error| JsValue::from_str(&error.to_string()))?,
        state,
        view,
    )
    .map_err(|error| JsValue::from_str(&error.to_string()))?
    .run();
    until(|| requests.borrow().resolvers.contains_key(&0)).await?;
    assert_eq!(
        hooks
            .borrow()
            .first()
            .map(|(phase, value)| (*phase, value.as_str())),
        Some(("build", "0")),
        "build hook sees applied inner properties"
    );
    let old = node::<HtmlElement>("target");
    assert_eq!(old.tag_name(), "BUTTON", "initial custom element");
    assert_eq!(
        style_value("cascade", "margin-left")?,
        "21px",
        "initial longhand"
    );
    assert!(
        node::<HtmlInputElement>("overwritten-checked").checked(),
        "initial outermost boolean"
    );
    let geometry = Geometry::capture();
    geometry.initial()?;
    let pointer = node::<Element>("pointer-target");
    exercise_initial_pointer(&pointer)?;
    let forms = Forms::capture();
    forms.initial()?;
    old.click();
    assert_eq!(text("count"), "1", "initial click");
    forms.after_click()?;
    click("advance");
    assert!(
        node::<HtmlInputElement>("overwritten-checked").checked(),
        "shadowed boolean change"
    );
    forms.after_advance()?;
    assert_eq!(
        hooks
            .borrow()
            .last()
            .map(|(phase, value)| (*phase, value.as_str())),
        Some(("rebuild", "1")),
        "rebuild hook sees the newly applied value"
    );
    geometry.retained()?;
    let current = replacement_and_events(&old, &pointer).await?;
    exercise_pointer_blur().await?;
    assert_eq!(
        forms.select.value(),
        "second",
        "unchanged model rejects external selection"
    );
    click("advance");
    assert!(
        !node::<HtmlInputElement>("overwritten-checked").checked(),
        "changed outermost boolean"
    );
    forms.cleared();
    assert_eq!(
        hooks
            .borrow()
            .last()
            .map(|(phase, value)| (*phase, value.as_str())),
        Some(("teardown", "1")),
        "teardown hook sees the last retained DOM value"
    );
    changed_event(&current).await?;
    exercise_requests(&requests).await
}
