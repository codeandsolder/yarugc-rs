// Copyright 2018 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use std::any::TypeId;
use std::borrow::Cow;
use std::mem::Discriminant;

use accesskit::{Node, Role};
use tracing::{Span, trace_span};

use crate::core::keyboard::{Key, KeyState, NamedKey};
use crate::core::{
    AccessCtx, AccessEvent, ArcStr, BrushIndex, ChildrenIds, CursorIcon, EventCtx, Ime, LayoutCtx,
    MeasureCtx, PaintCtx, PlainEditorAccessibility, PointerButton, PointerButtonEvent,
    PointerEvent, PointerUpdate, PropertiesMut, PropertiesRef, Property, QueryCtx, RegisterCtx,
    StyleProperty, TextAccessibilityTarget, TextEvent, Update, UpdateCtx, Widget, WidgetId,
    WidgetMut, render_text, set_accesskit_brush_properties,
};
use crate::imaging::Painter;
use crate::kurbo::{Affine, Axis, Point, Rect, Size};
use crate::layout::{AsUnit, LenReq, Length};
use crate::parley::PlainEditor;
use crate::parley::editing::Generation;
use crate::properties::{CaretColor, ContentColor, SelectionColor};
use crate::theme::default_text_styles;
use crate::util::bounding_box_to_rect;
use crate::util::debug_panic;
use crate::{TextAlign, theme};

// Inherit the resolved parent property after registration and property updates.
pub(super) fn inherit_property<
    P: Property,
    Q: Property,
    W: Widget + crate::core::FromDynWidget + ?Sized,
>(
    ctx: &mut UpdateCtx<'_>,
    child: WidgetId,
    map: impl FnOnce(P) -> Q + Send + 'static,
) {
    ctx.mutate_self_later::<dyn Widget>(move |mut parent| {
        let property = map(parent.get_prop::<P>().clone());
        if let Some(mut child) = parent.ctx.get_mut::<W>(child) {
            child.insert_prop(property);
        }
    });
}

/// `TextArea` implements the core of interactive text.
///
/// It is used to implement [`TextInput`](super::TextInput) and [`Prose`](super::Prose).
/// It is rare that you will use a raw `TextArea` as a widget in your app; most users
/// should prefer one of those wrappers.
///
/// This ensures that the editable and read-only text have the same text selection and
/// copy/paste behaviour.
///
/// The `USER_EDITABLE` const generic parameter determines whether the text area's contents can be
/// edited by the user of the app.
/// This is true for `TextInput` and false for `Prose`.
///
/// This widget emits [`TextAction`] only when `USER_EDITABLE` is true.
///
/// The exact semantics of how much horizontal space this widget takes up has not been determined.
/// In particular, this has consequences when the text alignment is set.
// TODO: RichTextInput 👀
// TODO: Support for links - https://github.com/linebender/xilem/issues/360
pub struct TextArea<const USER_EDITABLE: bool> {
    /// The underlying `PlainEditor`, which provides a high-level interface for us to dispatch into.
    editor: PlainEditor<BrushIndex>,
    accessibility: PlainEditorAccessibility,
    // Parley currently exposes only a setter for its alignment.
    text_alignment: TextAlign,
    // Parley replaces the selection when composition starts. Retain that
    // text until commit so cancellation can restore the original selection.
    preedit_replaced: Option<String>,
    /// Placeholder text exposed to accessibility APIs by an editable text area.
    placeholder: ArcStr,
    /// The generation of `editor` which we have rendered.
    ///
    /// TODO: Split into rendered and layout generation. This will make the `edited` mechanism in [`on_text_event`](Widget::on_text_event).
    rendered_generation: Generation,

    /// Whether to wrap words in this area.
    ///
    /// Note that if clipping is desired, that should be added by the parent widget.
    /// Can be set using [`set_word_wrap`](Self::set_word_wrap).
    word_wrap: bool,
    /// The value of `max_advance` when this layout was last calculated.
    ///
    /// If it has changed, we need to re-perform line-breaking.
    last_max_advance: Option<f32>,

    /// Whether to hint whilst drawing the text.
    ///
    /// Should be disabled whilst an animation involving this text is ongoing.
    /// Can be set using [`set_hint`](Self::set_hint).
    // TODO: What classes of animations? I.e does scrolling count?
    hint: bool,

    /// What key combination should trigger a newline insertion.
    /// If this is set to `InsertNewline::OnEnter` then `Enter` will insert a newline and _not_ trigger a [`TextAction::Entered`] event.
    insert_newline: InsertNewline,

    /// Whether to show the cursor, used for the blink animation.
    anim_cursor_visible: bool,

    /// Previous interval (ms), used for the cursor's blink animation.
    anim_prev_interval: u64,

    /// Time elapsed (ms) to calculate the timeout of the cursor's blink animation.
    anim_elapsed: u64,
}

impl<const EDITABLE: bool> std::fmt::Debug for TextArea<EDITABLE> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextArea")
            .field("editable", &EDITABLE)
            .field("composing", &self.editor.is_composing())
            .field("text_alignment", &self.text_alignment)
            .field("word_wrap", &self.word_wrap)
            .field("last_max_advance", &self.last_max_advance)
            .field("hint", &self.hint)
            .field("insert_newline", &self.insert_newline)
            .field("anim_cursor_visible", &self.anim_cursor_visible)
            .finish_non_exhaustive()
    }
}

// --- MARK: BUILDERS
impl TextArea<true> {
    /// Creates a new `TextArea` which can be edited.
    ///
    /// Useful for creating a styled [`TextInput`](super::TextInput).
    // This is written out fully to appease rust-analyzer; StyleProperty is imported but not recognised.
    /// To change the font size, use `with_style`, setting [`StyleProperty::FontSize`](crate::parley::StyleProperty::FontSize).
    #[must_use = "Use the returned value."]
    pub fn new_editable(text: &str) -> Self {
        Self::new(text)
    }
}

impl TextArea<false> {
    /// Creates a new `TextArea` which cannot be edited by the user.
    ///
    /// Useful for creating a styled [`Prose`](super::Prose).
    // This is written out fully to appease rust-analyzer; StyleProperty is imported but not recognised.
    /// To change the font size, use `with_style`, setting [`StyleProperty::FontSize`](crate::parley::StyleProperty::FontSize).
    #[must_use = "Use the returned value."]
    pub fn new_immutable(text: &str) -> Self {
        Self::new(text)
    }
}

impl<const EDITABLE: bool> TextArea<EDITABLE> {
    /// Creates a new `TextArea` with the given text and default settings.
    ///
    // This is written out fully to appease rust-analyzer; StyleProperty is imported but not recognised.
    /// To change the font size, use `with_style`, setting [`StyleProperty::FontSize`](crate::parley::StyleProperty::FontSize).
    #[must_use = "Use the returned value."]
    pub fn new(text: &str) -> Self {
        let mut editor = PlainEditor::new(theme::TEXT_SIZE_NORMAL);
        default_text_styles(editor.edit_styles());
        editor.set_text(text);
        Self {
            editor,
            accessibility: PlainEditorAccessibility::default(),
            text_alignment: TextAlign::default(),
            preedit_replaced: None,
            placeholder: "".into(),
            rendered_generation: Generation::default(),
            word_wrap: true,
            last_max_advance: None,
            hint: true,
            insert_newline: InsertNewline::default(),
            anim_cursor_visible: true,
            anim_prev_interval: 0,
            anim_elapsed: 0,
        }
    }

    /// Sets a style property for the new text area.
    ///
    /// Style properties set by this method include [text size], [font family], [font weight],
    /// and [variable font parameters]. The styles inserted here apply to the entire text;
    /// we currently do not support inline rich text.
    ///
    /// Setting [`StyleProperty::Brush`] is not supported.
    /// Use [`ContentColor`] property instead.
    /// This is also not additive for [font family],
    /// and instead overwrites any previous font stack.
    ///
    /// To set a style property on an active text area, use [`insert_style`](Self::insert_style).
    ///
    /// [text size]: crate::parley::StyleProperty::FontSize
    /// [font family]: crate::parley::StyleProperty::FontFamily
    /// [font weight]: crate::parley::StyleProperty::FontWeight
    /// [variable font parameters]: crate::parley::StyleProperty::FontVariations
    /// [`StyleProperty::Brush`]: crate::parley::StyleProperty::Brush
    #[track_caller]
    #[must_use = "Use the configured value."]
    pub fn with_style(mut self, property: impl Into<StyleProperty>) -> Self {
        self.insert_style_inner(property.into());
        self
    }

    /// Sets a style property for the new text area, returning the old value.
    ///
    /// Most users should prefer [`with_style`](Self::with_style) instead.
    pub fn try_with_style(
        mut self,
        property: impl Into<StyleProperty>,
    ) -> (Self, Option<StyleProperty>) {
        let old = self.insert_style_inner(property.into());
        (self, old)
    }

    /// Control [word wrapping](https://en.wikipedia.org/wiki/Line_wrap_and_word_wrap) for the new text area.
    ///
    /// When enabled, the text will be laid out to fit within the available width.
    /// If word wrapping is disabled, the text will likely flow past the available area.
    /// Note that parent widgets will often clip this, so the overflow will not be visible.
    ///
    /// This widget does not currently support scrolling to the cursor,
    /// so it is recommended to leave word wrapping enabled.
    ///
    /// To modify this on an active text area, use [`set_word_wrap`](Self::set_word_wrap).
    #[must_use = "Use the returned value."]
    pub const fn with_word_wrap(mut self, wrap_words: bool) -> Self {
        self.word_wrap = wrap_words;
        self
    }

    /// Sets the [text alignment](https://en.wikipedia.org/wiki/Typographic_alignment) of the text.
    ///
    /// To modify this on an active text area, use [`set_text_alignment`](Self::set_text_alignment).
    #[must_use = "Use the returned value."]
    pub fn with_text_alignment(mut self, text_alignment: TextAlign) -> Self {
        self.text_alignment = text_alignment;
        self.editor.set_alignment(text_alignment);
        self
    }

    /// Sets whether [hinting](https://en.wikipedia.org/wiki/Font_hinting) will be used for this text area.
    ///
    /// Hinting is a process where text is drawn "snapped" to pixel boundaries to improve fidelity.
    /// The default is true, i.e. hinting is enabled by default.
    ///
    /// This should be set to false if the text area will be animated at creation.
    /// The kinds of relevant animations include changing variable font parameters,
    /// translating or scaling.
    /// Failing to do so will likely lead to an unpleasant shimmering effect, as different parts of the
    /// text "snap" at different times.
    ///
    /// To modify this on an active text area, use [`set_hint`](Self::set_hint).
    /// You should do so as an animation starts and ends.
    // TODO: Should we tell each widget if smooth scrolling is ongoing so they can disable their hinting?
    // Alternatively, we should automate disabling hinting at the Vello layer when composing.
    #[must_use = "Use the returned value."]
    pub const fn with_hint(mut self, hint: bool) -> Self {
        self.hint = hint;
        self
    }

    /// Configures how this text area handles the user pressing Enter <kbd>↵</kbd>.
    #[must_use = "Use the returned value."]
    pub const fn with_insert_newline(mut self, insert_newline: InsertNewline) -> Self {
        self.insert_newline = insert_newline;
        self
    }

    /// Shared logic between `with_style` and `insert_style`
    #[track_caller]
    fn insert_style_inner(&mut self, property: StyleProperty) -> Option<StyleProperty> {
        if let StyleProperty::Brush(idx @ BrushIndex(1..))
        | StyleProperty::UnderlineBrush(Some(idx @ BrushIndex(1..)))
        | StyleProperty::StrikethroughBrush(Some(idx @ BrushIndex(1..))) = &property
        {
            debug_panic!(
                "Can't set a non-zero brush index ({idx:?}) on a `TextArea`, as it only supports global styling.\n\
                To modify the active brush, use `set_brush` or `with_brush` instead"
            );
            None
        } else {
            self.editor.edit_styles().insert(property)
        }
    }
}

// --- MARK: METHODS
impl<const EDITABLE: bool> TextArea<EDITABLE> {
    /// Returns the current text of this text area.
    ///
    /// To update the text of an active text area, use [`reset_text`](Self::reset_text).
    ///
    /// Returns committed text, excluding any in-progress IME preedit and
    /// including the original selection it temporarily replaced.
    /// Borrows the editor buffer when there is no active composition.
    #[must_use = "Use the returned value."]
    pub fn text(&self) -> Cow<'_, str> {
        let Some(range) = self.editor.raw_compose() else {
            return Cow::Borrowed(self.editor.raw_text());
        };
        let raw = self.editor.raw_text();
        let replaced = self.preedit_replaced.as_deref().unwrap_or_default();
        let mut committed = String::with_capacity(raw.len() - range.len() + replaced.len());
        committed.push_str(&raw[..range.start]);
        committed.push_str(replaced);
        committed.push_str(&raw[range.end..]);
        Cow::Owned(committed)
    }

    /// Returns the text alignment currently configured for this area.
    #[must_use = "Use the returned alignment."]
    pub const fn text_alignment(&self) -> TextAlign {
        self.text_alignment
    }

    /// Check if this text area holds nothing, including IME preedit content.
    #[must_use = "Use the returned value."]
    pub fn is_empty(&self) -> bool {
        self.editor.raw_text().is_empty()
    }

    /// Returns the IME area from the editor, accounting for padding.
    ///
    /// This should only be called when the editor layout is available.
    fn ime_area(&self) -> Rect {
        debug_assert!(
            self.editor.try_layout().is_some(),
            "TextArea::ime_area should only be called when the editor layout is available"
        );
        bounding_box_to_rect(self.editor.ime_cursor_area())
    }
}

// --- MARK: WIDGETMUT
impl<const EDITABLE: bool> TextArea<EDITABLE> {
    /// Sets font styling for an active text area.
    ///
    /// Style properties set by this method include [text size], [font family], [font weight],
    /// and [variable font parameters]. The styles inserted here apply to the entire text;
    /// we currently do not support inline rich text.
    ///
    /// Setting [`StyleProperty::Brush`] is not supported.
    /// Use [`ContentColor`] property instead.
    /// This is also not additive for [font family],
    /// and instead overwrites any previous font stack.
    ///
    /// This is the runtime equivalent of [`with_style`](Self::with_style).
    ///
    /// [text size]: crate::parley::StyleProperty::FontSize
    /// [font family]: crate::parley::StyleProperty::FontFamily
    /// [font weight]: crate::parley::StyleProperty::FontWeight
    /// [variable font parameters]: crate::parley::StyleProperty::FontVariations
    /// [`StyleProperty::Brush`]: crate::parley::StyleProperty::Brush
    #[track_caller]
    pub fn insert_style(
        this: &mut WidgetMut<'_, Self>,
        property: impl Into<StyleProperty>,
    ) -> Option<StyleProperty> {
        let old = this.widget.insert_style_inner(property.into());

        this.ctx.request_layout();
        old
    }

    /// [Retains](std::vec::Vec::retain) only the styles for which `f` returns true.
    ///
    /// Styles which are removed return to Parley's default values.
    /// In most cases, these are the defaults for this widget.
    ///
    /// Of note, behaviour is unspecified for unsetting the [`FontSize`](crate::parley::StyleProperty::FontSize).
    pub fn retain_styles(this: &mut WidgetMut<'_, Self>, f: impl FnMut(&StyleProperty) -> bool) {
        this.widget.editor.edit_styles().retain(f);

        this.ctx.request_layout();
    }

    /// Removes the style with the discriminant `property`.
    ///
    /// Styles which are removed return to Parley's default values.
    /// In most cases, these are the defaults for this widget.
    ///
    /// To get the discriminant requires constructing a valid `StyleProperty` for the
    /// the desired property and passing it to [`core::mem::discriminant`].
    /// Getting this discriminant is usually possible in a `const` context.
    ///
    /// Of note, behaviour is unspecified for unsetting the [`FontSize`](crate::parley::StyleProperty::FontSize).
    pub fn remove_style(
        this: &mut WidgetMut<'_, Self>,
        property: Discriminant<StyleProperty>,
    ) -> Option<StyleProperty> {
        let old = this.widget.editor.edit_styles().remove(property);

        this.ctx.request_layout();
        old
    }

    /// Sets the text displayed in this widget.
    ///
    /// This is likely to be disruptive if the user is focused on this widget,
    /// as it does not retain selections, and may cause undesirable interactions with IME.
    pub fn reset_text(this: &mut WidgetMut<'_, Self>, new_text: &str) {
        // If the IME is currently composing, we need to clear the compose first. This is quite
        // disruptive, but we've warned about that. The platform's state is not reset, and the
        // preedit will show up again when the platform updates it.
        if this.widget.editor.is_composing() {
            let (fctx, lctx) = this.ctx.text_contexts();
            this.widget.editor.driver(fctx, lctx).clear_compose();
        }
        this.widget.preedit_replaced = None;
        this.widget.editor.set_text(new_text);

        let (fctx, lctx) = this.ctx.text_contexts();
        this.widget.editor.driver(fctx, lctx).move_to_text_end();

        this.ctx.request_layout();
    }

    /// Sets [word wrapping](https://en.wikipedia.org/wiki/Line_wrap_and_word_wrap) for the text area.
    ///
    /// When enabled, the text will be laid out to fit within the available width.
    /// If word wrapping is disabled, the text will likely flow past the available area.
    /// Note that parent widgets will often clip this, so the overflow will not be visible.
    ///
    /// This widget does not currently support scrolling to the cursor,
    /// so it is recommended to leave word wrapping enabled.
    ///
    /// The runtime equivalent of [`with_word_wrap`](Self::with_word_wrap).
    pub fn set_word_wrap(this: &mut WidgetMut<'_, Self>, wrap_words: bool) {
        if this.widget.word_wrap != wrap_words {
            this.widget.word_wrap = wrap_words;
            this.ctx.request_layout();
        }
    }

    /// Sets the [text alignment](https://en.wikipedia.org/wiki/Typographic_alignment) of the text.
    ///
    /// The runtime equivalent of [`with_text_alignment`](Self::with_text_alignment).
    pub fn set_text_alignment(this: &mut WidgetMut<'_, Self>, text_alignment: TextAlign) {
        if this.widget.text_alignment != text_alignment {
            this.widget.text_alignment = text_alignment;
            this.widget.editor.set_alignment(text_alignment);
            this.ctx.request_layout();
        }
    }

    /// Configures how this text area handles the user pressing Enter <kbd>↵</kbd>.
    pub fn set_insert_newline(this: &mut WidgetMut<'_, Self>, insert_newline: InsertNewline) {
        if this.widget.insert_newline != insert_newline {
            this.widget.insert_newline = insert_newline;
            this.ctx.request_accessibility_update();
        }
    }

    pub(super) fn set_placeholder(this: &mut WidgetMut<'_, Self>, placeholder: impl Into<ArcStr>) {
        let placeholder = placeholder.into();
        if this.widget.placeholder != placeholder {
            this.widget.placeholder = placeholder;
            this.ctx.request_accessibility_update();
        }
    }

    /// Sets whether [hinting](https://en.wikipedia.org/wiki/Font_hinting) will be used for this text area.
    ///
    /// The runtime equivalent of [`with_hint`](Self::with_hint).
    /// For full documentation, see that method.
    pub fn set_hint(this: &mut WidgetMut<'_, Self>, hint: bool) {
        if this.widget.hint != hint {
            this.widget.hint = hint;
            this.ctx.request_paint_only();
        }
    }

    /// Sets the selection to the given byte range.
    ///
    /// No-op while IME composition is active or if either index is not a char boundary.
    pub fn select_byte_range(this: &mut WidgetMut<'_, Self>, start: usize, end: usize) {
        if this.widget.editor.is_composing() {
            return;
        }
        let (fctx, lctx) = this.ctx.text_contexts();
        this.widget
            .editor
            .driver(fctx, lctx)
            .select_byte_range(start, end);
        this.ctx.request_render();
    }

    /// Sets the selection to the first instance of the given text.
    ///
    /// This is mostly useful for testing.
    ///
    /// No-op if the text isn't found.
    pub fn select_text(this: &mut WidgetMut<'_, Self>, text: &str) {
        let Some(start) = this.widget.text().find(text) else {
            return;
        };
        let end = start + text.len();
        Self::select_byte_range(this, start, end);
    }
}

/// Text in a text area has been changed or submitted with enter.
#[derive(PartialEq, Eq, Debug)]
// TODO: Should this be two different structs?
pub enum TextAction {
    /// The text has been changed.
    Changed(String),
    /// The text has been submitted with the enter key.
    ///
    /// Whether this action gets emitted depends on the [`InsertNewline`] setting
    /// and with [`InsertNewline::OnShiftEnter`] also on if the shift key is pressed.
    Entered(String),
    /// The Escape key was pressed, signalling a cancel action.
    Cancelled,
    // TODO: TextCursor changed, ImeChanged
}

impl<const EDITABLE: bool> TextArea<EDITABLE> {
    fn navigate_key(
        &mut self,
        ctx: &mut EventCtx<'_>,
        key: &Key,
        shift: bool,
        action_mod: bool,
    ) -> bool {
        let (fctx, lctx) = ctx.text_contexts();
        let mut drv = self.editor.driver(fctx, lctx);
        match key {
            Key::Named(NamedKey::ArrowLeft) => {
                if action_mod {
                    if shift {
                        drv.select_word_left();
                    } else {
                        drv.move_word_left();
                    }
                } else if shift {
                    drv.select_left();
                } else {
                    drv.move_left();
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                if action_mod {
                    if shift {
                        drv.select_word_right();
                    } else {
                        drv.move_word_right();
                    }
                } else if shift {
                    drv.select_right();
                } else {
                    drv.move_right();
                }
            }
            Key::Named(NamedKey::ArrowUp) => {
                if shift {
                    drv.select_up();
                } else {
                    drv.move_up();
                }
            }
            Key::Named(NamedKey::ArrowDown) => {
                if shift {
                    drv.select_down();
                } else {
                    drv.move_down();
                }
            }
            Key::Named(NamedKey::Home) => {
                if action_mod {
                    if shift {
                        drv.select_to_text_start();
                    } else {
                        drv.move_to_text_start();
                    }
                } else if shift {
                    drv.select_to_line_start();
                } else {
                    drv.move_to_line_start();
                }
            }
            Key::Named(NamedKey::End) => {
                if action_mod {
                    if shift {
                        drv.select_to_text_end();
                    } else {
                        drv.move_to_text_end();
                    }
                } else if shift {
                    drv.select_to_line_end();
                } else {
                    drv.move_to_line_end();
                }
            }
            _ => return false,
        }
        true
    }

    fn edit_key(
        &mut self,
        ctx: &mut EventCtx<'_>,
        key: &Key,
        shift: bool,
        action_mod: bool,
    ) -> Option<bool> {
        let (fctx, lctx) = ctx.text_contexts();
        let mut edited = false;
        match key {
            // Cut
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            Key::Character(x) if EDITABLE && action_mod && x.as_str().eq_ignore_ascii_case("x") => {
                if let Some(text) = self.editor.selected_text()
                    && !text.is_empty()
                {
                    let text = text.to_string();
                    self.editor.driver(fctx, lctx).delete_selection();
                    edited = true;
                    ctx.set_clipboard(text);
                }
            }
            // Copy
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            Key::Character(c) if action_mod && c.as_str().eq_ignore_ascii_case("c") => {
                if let Some(text) = self.editor.selected_text()
                    && !text.is_empty()
                {
                    ctx.set_clipboard(text.to_string());
                }
            }
            Key::Character(a) if action_mod && a.as_str().eq_ignore_ascii_case("a") => {
                let mut drv = self.editor.driver(fctx, lctx);

                if shift {
                    drv.collapse_selection();
                } else {
                    drv.select_all();
                }
            }
            Key::Named(NamedKey::Delete) if EDITABLE => {
                let mut drv = self.editor.driver(fctx, lctx);
                if action_mod {
                    drv.delete_word();
                } else {
                    drv.delete();
                }

                edited = true;
            }
            Key::Named(NamedKey::Backspace) if EDITABLE => {
                let mut drv = self.editor.driver(fctx, lctx);
                if action_mod {
                    drv.backdelete_word();
                } else {
                    drv.backdelete();
                }

                edited = true;
            }
            Key::Character(sp) if EDITABLE && sp.as_str() == " " => {
                self.editor
                    .driver(fctx, lctx)
                    .insert_or_replace_selection(" ");
                edited = true;
            }
            Key::Named(NamedKey::Enter) if EDITABLE => {
                let insert_newline = match self.insert_newline {
                    InsertNewline::OnEnter => true,
                    InsertNewline::OnShiftEnter => shift,
                    InsertNewline::Never => false,
                };
                if insert_newline {
                    let (fctx, lctx) = ctx.text_contexts();
                    self.editor
                        .driver(fctx, lctx)
                        .insert_or_replace_selection("\n");
                    edited = true;
                } else {
                    ctx.submit_action::<TextAction>(TextAction::Entered(self.text().into_owned()));
                }
            }

            Key::Named(NamedKey::Tab) => {
                // Intentionally do nothing so that tabbing from a TextInput/Prose works.
                // Note that this doesn't allow input of the tab character; we need to be more clever here at some point
                return None;
            }
            Key::Named(NamedKey::Escape) if EDITABLE => {
                ctx.submit_action::<TextAction>(TextAction::Cancelled);
            }
            Key::Character(text) if EDITABLE => {
                self.editor
                    .driver(fctx, lctx)
                    .insert_or_replace_selection(text);
                edited = true;
            }
            _ => {
                // Do nothing, don't set as handled.
                return None;
            }
        }
        Some(edited)
    }

    fn handle_keyboard(&mut self, ctx: &mut EventCtx<'_>, key_event: &crate::core::KeyboardEvent) {
        if key_event.state != KeyState::Down || key_event.is_composing || self.editor.is_composing()
        {
            return;
        }
        let (shift, action_mod) = (
            key_event.modifiers.shift(),
            if cfg!(target_os = "macos") {
                key_event.modifiers.meta()
            } else {
                key_event.modifiers.ctrl()
            },
        );
        let edited = if self.navigate_key(ctx, &key_event.key, shift, action_mod) {
            false
        } else if let Some(edited) = self.edit_key(ctx, &key_event.key, shift, action_mod) {
            edited
        } else {
            return;
        };
        ctx.set_handled();
        let new_generation = self.editor.generation();
        if new_generation != self.rendered_generation {
            if edited {
                ctx.submit_action::<TextAction>(TextAction::Changed(self.text().into_owned()));
                ctx.request_layout();
            } else {
                ctx.request_render();
                ctx.set_ime_area(self.ime_area());
            }
            self.rendered_generation = new_generation;
        }
    }

    fn cancel_preedit(&mut self, ctx: &mut EventCtx<'_>) {
        let start = self.editor.raw_compose().as_ref().map(|range| range.start);
        let (fctx, lctx) = ctx.text_contexts();
        let mut driver = self.editor.driver(fctx, lctx);
        driver.clear_compose();
        if let Some((start, replaced)) = start.zip(self.preedit_replaced.take()) {
            driver.insert_or_replace_selection(&replaced);
            driver.select_byte_range(start, start + replaced.len());
        }
    }

    fn handle_ime(&mut self, ctx: &mut EventCtx<'_>, event: &Ime) {
        let committed = match event {
            Ime::Disabled => {
                self.cancel_preedit(ctx);
                false
            }
            Ime::Preedit(text, cursor) => {
                if text.is_empty() {
                    self.cancel_preedit(ctx);
                } else {
                    if !self.editor.is_composing() {
                        self.preedit_replaced = self.editor.selected_text().map(str::to_owned);
                    }
                    // Platform offsets are UTF-8 byte indices; ignore an invalid
                    // selection rather than forwarding it into the editor.
                    let cursor = cursor.filter(|(start, end)| {
                        text.is_char_boundary(*start) && text.is_char_boundary(*end)
                    });
                    let (fctx, lctx) = ctx.text_contexts();
                    self.editor.driver(fctx, lctx).set_compose(text, cursor);
                }
                false
            }
            Ime::Commit(text) => {
                self.replace_preedit(ctx, text);
                true
            }
            Ime::Enabled => false,
        };
        ctx.set_handled();
        self.finish_text_edit(ctx, committed);
    }

    fn replace_preedit(&mut self, ctx: &mut EventCtx<'_>, text: &str) {
        // Clearing the preedit moves the caret to its original start. The
        // original selection was already removed when composition began;
        // replacing it again would require unnecessary layout and reselection.
        self.preedit_replaced = None;
        let (fctx, lctx) = ctx.text_contexts();
        let mut driver = self.editor.driver(fctx, lctx);
        driver.clear_compose();
        driver.insert_or_replace_selection(text);
    }

    fn finish_text_edit(&mut self, ctx: &mut EventCtx<'_>, committed: bool) {
        let generation = self.editor.generation();
        if generation != self.rendered_generation {
            if committed {
                ctx.submit_action::<TextAction>(TextAction::Changed(self.text().to_string()));
            }
            ctx.request_layout();
            self.rendered_generation = generation;
        }
    }
}

// --- MARK: IMPL WIDGET
impl<const EDITABLE: bool> Widget for TextArea<EDITABLE> {
    type Action = TextAction;

    fn on_anim_frame(
        &mut self,
        ctx: &mut UpdateCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        interval: u64,
    ) {
        /// The time for a complete blink cycle, in milliseconds.
        /// For the first half (i.e. currently 0.5s) the cursor is shown, and for the second half,
        /// it is hidden.
        const CURSOR_BLINK_TIME: u64 = 1000;

        /// The timeout, in milliseconds, after which the cursor will stop blinking (i.e. stay
        /// solid).
        const CURSOR_BLINK_TIMEOUT: u64 = 10_000; // 10 seconds

        // TODO: These should be reading from the system settings, but we currently
        // aren't aware of a robust way to read that cross-platform.

        if ctx.is_window_focused() && ctx.is_focus_target() {
            if self.anim_elapsed < CURSOR_BLINK_TIMEOUT {
                let interval_ms = interval / 1_000_000; // ns to ms
                self.anim_prev_interval += interval_ms;
                self.anim_elapsed += interval_ms;

                if self.anim_prev_interval >= CURSOR_BLINK_TIME {
                    self.anim_prev_interval = self.anim_prev_interval.rem_euclid(CURSOR_BLINK_TIME);
                }

                // TODO: request timer here
                ctx.request_anim_frame();

                // Request paint only if changed.
                if self.anim_prev_interval < CURSOR_BLINK_TIME / 2 && !self.anim_cursor_visible {
                    self.anim_cursor_visible = true;
                    ctx.request_paint_only();
                } else if self.anim_prev_interval >= CURSOR_BLINK_TIME / 2
                    && self.anim_cursor_visible
                {
                    self.anim_cursor_visible = false;
                    ctx.request_paint_only();
                }
            } else if !self.anim_cursor_visible {
                // Request paint only if changed.
                self.anim_cursor_visible = true;
                ctx.request_paint_only();
            }
        }
    }

    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if self.editor.is_composing() {
            return;
        }

        match event {
            PointerEvent::Down(PointerButtonEvent {
                button: Some(PointerButton::Primary),
                state,
                ..
            }) => {
                let Some((x, y)) =
                    super::text_layout::parley_point(ctx.local_position(state.position))
                else {
                    return;
                };
                let (fctx, lctx) = ctx.text_contexts();
                let mut drv = self.editor.driver(fctx, lctx);
                match state.count {
                    2 => drv.select_word_at_point(x, y),
                    3 => {
                        drv.select_hard_line_at_point(x, y);
                    }
                    _ => {
                        if state.modifiers.shift() {
                            drv.shift_click_extension(x, y);
                        } else {
                            drv.move_to_point(x, y);
                        }
                    }
                }
                let new_generation = self.editor.generation();
                if new_generation != self.rendered_generation {
                    ctx.request_render();
                    ctx.set_ime_area(self.ime_area());
                    self.rendered_generation = new_generation;
                }
                ctx.request_focus();
                ctx.capture_pointer();
            }
            PointerEvent::Move(PointerUpdate { current, .. }) if ctx.is_active() => {
                let Some((x, y)) =
                    super::text_layout::parley_point(ctx.local_position(current.position))
                else {
                    return;
                };
                let (fctx, lctx) = ctx.text_contexts();
                self.editor
                    .driver(fctx, lctx)
                    .extend_selection_to_point(x, y);
                let new_generation = self.editor.generation();
                if new_generation != self.rendered_generation {
                    ctx.request_render();
                    ctx.set_ime_area(self.ime_area());
                    self.rendered_generation = new_generation;
                }
            }
            _ => {}
        }
    }

    fn on_text_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &TextEvent,
    ) {
        // Reset the blink animation.
        self.anim_prev_interval = 0;
        self.anim_elapsed = 0;
        ctx.request_anim_frame();

        match event {
            TextEvent::Keyboard(key_event) => self.handle_keyboard(ctx, key_event),

            TextEvent::WindowFocusChange(_) => {
                // To use a different selection color when unfocused.
                ctx.request_paint_only();
            }

            TextEvent::Ime(event) if EDITABLE => {
                self.handle_ime(ctx, event);
            }
            TextEvent::ClipboardPaste(text) if EDITABLE => {
                self.replace_preedit(ctx, text);
                ctx.set_handled();
                self.finish_text_edit(ctx, true);
            }
            _ => {}
        }
    }

    fn accepts_focus(&self) -> bool {
        EDITABLE
    }

    fn accepts_text_input(&self) -> bool {
        EDITABLE
    }

    fn on_access_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &AccessEvent,
    ) {
        if event.action == accesskit::Action::SetTextSelection {
            if self.editor.is_composing() {
                return;
            }

            if let Some(accesskit::ActionData::SetTextSelection(selection)) = &event.data {
                let (fctx, lctx) = ctx.text_contexts();
                self.accessibility
                    .select_from_access_selection(&mut self.editor.driver(fctx, lctx), selection);
                let new_generation = self.editor.generation();
                if new_generation != self.rendered_generation {
                    ctx.request_render();
                    ctx.set_ime_area(self.ime_area());
                    self.rendered_generation = new_generation;
                }
            }
        }
    }

    fn register_children(&mut self, _ctx: &mut RegisterCtx<'_>) {}

    fn property_changed(&mut self, ctx: &mut UpdateCtx<'_>, property_type: TypeId) {
        CaretColor::prop_changed(ctx, property_type);
        ContentColor::prop_changed(ctx, property_type);
        SelectionColor::prop_changed(ctx, property_type);
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _props: &mut PropertiesMut<'_>, event: &Update) {
        match event {
            Update::FontsChanged => {
                // HACK: We force the editor to relayout by pretending to edit the styles.
                //       We know that the lifecycle of dirty tracking in Parley's
                //       editor will need to change eventually anyway...
                let _ = self.editor.edit_styles();
                ctx.request_layout();
            }
            Update::FocusChanged(_) => {
                ctx.request_render();
            }
            Update::DisabledChanged(_) => {
                // We might need to use the disabled brush, and stop displaying the selection.
                ctx.request_render();
            }
            _ => {}
        }
    }

    fn measure(
        &mut self,
        ctx: &mut MeasureCtx<'_>,
        _props: &PropertiesRef<'_>,
        axis: Axis,
        len_req: LenReq,
        cross_length: Option<Length>,
    ) -> Length {
        let max_advance =
            super::text_layout::measure_max_advance(self.word_wrap, axis, len_req, cross_length);

        let mut reset_max_advance = None;
        if self.last_max_advance != max_advance {
            reset_max_advance = Some(self.last_max_advance);
            self.editor.set_width(max_advance);
            self.last_max_advance = max_advance;
        }

        // TODO: PlainEditor::layout will do alignment and all,
        //       but that's potentially wasted work for measure.
        //       Should probably split up that PlainEditor method.

        let (fctx, lctx) = ctx.text_contexts();
        let layout = self.editor.layout(fctx, lctx);
        let text_width = max_advance.unwrap_or_else(|| layout.full_width());
        let text_size = Size::new(text_width.into(), layout.height().into());

        let length = text_size.get_coord(axis);

        // TODO: Remove this hack and do efficient side-effect free measurement with no alignment
        // HACK: Perform layout again with the old value so that speculative measure() calls
        //       won't affect paint() calls which expect the old layout() result to be present.
        if let Some(reset_max_advance) = reset_max_advance {
            self.editor.set_width(reset_max_advance);
            self.last_max_advance = reset_max_advance;
            self.editor.refresh_layout(fctx, lctx);
        }

        length.px()
    }

    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _props: &PropertiesRef<'_>, size: Size) {
        // Currently we only support the common horizontal-tb writing mode,
        // so we hardcode the assumption that inline axis is horizontal.
        let inline = Axis::Horizontal;

        let inline_space = super::text_layout::parley_width(size.get_coord(inline));

        let max_advance = if self.word_wrap {
            Some(inline_space)
        } else {
            None
        };

        if self.last_max_advance != max_advance {
            self.editor.set_width(max_advance);
            self.last_max_advance = max_advance;
        }

        let new_generation = self.editor.generation();
        if new_generation != self.rendered_generation {
            self.rendered_generation = new_generation;
        }

        let (fctx, lctx) = ctx.text_contexts();
        let layout = self.editor.layout(fctx, lctx);

        if let (Some(line_first), Some(line_last)) =
            (layout.get(0), layout.get(layout.len().saturating_sub(1)))
        {
            let first_baseline = f64::from(line_first.metrics().baseline);
            let last_baseline = f64::from(line_last.metrics().baseline);
            ctx.set_baselines(first_baseline, last_baseline);
        } else {
            ctx.clear_baselines();
        }

        ctx.set_ime_area(self.ime_area());
    }

    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        let layout = if let Some(layout) = self.editor.try_layout() {
            layout
        } else {
            debug_panic!("Widget `layout` should have happened before paint");
            let (fctx, lctx) = ctx.text_contexts();
            // The `layout` method takes `&mut self`, so we get borrow-checker errors if we return it from this block.
            self.editor.refresh_layout(fctx, lctx);
            let Some(layout) = self.editor.try_layout() else {
                return;
            };
            layout
        };
        if ctx.is_focus_target() {
            let (caret_color, selection_color) = {
                let cache = ctx.property_cache();
                (
                    props.get::<CaretColor>(cache).color,
                    props.get::<SelectionColor>(cache).color,
                )
            };
            for (rect, _) in &self.editor.selection_geometry() {
                let rect = bounding_box_to_rect(*rect);
                painter.fill(rect, selection_color).draw();
            }
            if let Some(cursor) = self.editor.cursor_geometry(1.5)
                && self.anim_cursor_visible
                && ctx.is_window_focused()
            {
                let rect = bounding_box_to_rect(cursor);
                painter.fill(rect, caret_color).draw();
            }
        }

        let cache = ctx.property_cache();
        let text_color = props.get::<ContentColor>(cache);

        render_text(
            painter,
            Affine::IDENTITY,
            layout,
            &[text_color.color.into()],
            self.hint,
        );
    }

    fn get_cursor(&self, _ctx: &QueryCtx<'_>, _pos: Point) -> CursorIcon {
        CursorIcon::Text
    }

    fn accessibility_role(&self) -> Role {
        if EDITABLE {
            match self.insert_newline {
                InsertNewline::OnShiftEnter | InsertNewline::OnEnter => Role::MultilineTextInput,
                InsertNewline::Never => Role::TextInput,
            }
        } else {
            Role::Document
        }
    }

    fn accessibility(
        &mut self,
        ctx: &mut AccessCtx<'_>,
        props: &PropertiesRef<'_>,
        node: &mut Node,
    ) {
        if !EDITABLE {
            node.set_read_only();
        }
        if !self.placeholder.is_empty() {
            node.set_placeholder(self.placeholder.to_string());
        }

        let cache = ctx.property_cache();
        let text_color = props.get::<ContentColor>(cache);
        let text_origin_in_border_box_space = Point::ORIGIN + ctx.border_box_translation();

        let updated = self.accessibility.build_nodes(
            &self.editor,
            TextAccessibilityTarget {
                update: ctx.tree_update(),
                parent: node,
                origin: text_origin_in_border_box_space,
            },
            AccessCtx::next_node_id,
            |node, style| set_accesskit_brush_properties(node, style, &[text_color.color.into()]),
        );

        let Some(()) = updated else {
            // We always perform layout before accessibility, so this panic should be unreachable.
            debug_panic!("Could not generate accessibility nodes for text area");
            return;
        };
    }

    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::new()
    }

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("TextArea", id = id.trace())
    }

    fn get_debug_text(&self) -> Option<String> {
        Some(self.editor.text().chars().take(100).collect())
    }
}

/// When to insert a newline in a text area.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum InsertNewline {
    /// Insert a newline when the user presses Enter.
    ///
    /// Note that if this is enabled, then the text area will never emit a [`TextAction::Entered`] event.
    OnEnter,
    /// Insert a newline when the user presses Shift+Enter.
    OnShiftEnter,
    /// Never insert a newline.
    #[default]
    Never,
}

// TODO: What other tests can we have? Some options:
// - Clicking in the right place changes the selection as expected?
// - Keyboard actions have expected results?

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use yarugc_ui_testing::{TestHarnessParams, assert_render_snapshot};

    use super::*;
    use crate::core::{KeyboardEvent, Modifiers, NewWidget, PropertySet};
    use crate::palette;
    use crate::testing::TestHarness;
    use crate::theme::test_property_set;
    // Tests of alignment happen in Prose.

    #[test]
    fn edit_wordwrap() {
        let base_with_wrapping = {
            let area = NewWidget::new(
                TextArea::new_immutable("String which will wrap").with_word_wrap(true),
            );

            let mut harness = TestHarness::create_with_size(test_property_set(), area, (60, 40));

            harness.render().unwrap()
        };

        {
            let area = NewWidget::new(
                TextArea::new_immutable("String which will wrap").with_word_wrap(false),
            );

            let mut harness = TestHarness::create_with_size(test_property_set(), area, (60, 40));

            let without_wrapping = harness.render().unwrap();

            // Hack: If we are using `SKIP_RENDER_TESTS`, the output image is a 1x1 white pixel
            // This means that the not equal comparison won't work, so we skip it.
            // We should have a more principled solution here (or even better, get render tests working on windows)
            if !std::env::var("SKIP_RENDER_TESTS").is_ok_and(|it| !it.is_empty()) {
                // We don't use assert_eq because we don't want rich assert
                assert!(
                    base_with_wrapping != without_wrapping,
                    "Word wrapping being disabled should be obvious"
                );
            }

            harness
                .edit_root_widget(|mut area| {
                    TextArea::set_word_wrap(&mut area, true);
                })
                .unwrap();

            let with_enabled_wrap = harness.render().unwrap();

            // We don't use assert_eq because we don't want rich assert
            assert!(
                base_with_wrapping == with_enabled_wrap,
                "Updating the word wrap should correctly update"
            );
        };
    }

    #[test]
    fn edit_textarea() {
        let test_params = TestHarnessParams::default().with_size((200, 20));

        let base_target = {
            let area = NewWidget::new(TextArea::new_immutable("Test string"))
                .with_props(PropertySet::new().with(ContentColor::new(palette::css::AZURE)));

            let mut harness = TestHarness::create_with(test_property_set(), area, test_params);

            harness.render().unwrap()
        };

        {
            let area = NewWidget::new(TextArea::new_immutable("Different string"))
                .with_props(PropertySet::new().with(ContentColor::new(palette::css::AZURE)));

            let mut harness = TestHarness::create_with(test_property_set(), area, test_params);

            harness
                .edit_root_widget(|mut area| {
                    TextArea::reset_text(&mut area, "Test string");
                })
                .unwrap();

            let with_updated_text = harness.render().unwrap();

            // We don't use assert_eq because we don't want rich assert
            assert!(
                base_target == with_updated_text,
                "Updating the text should match with base text"
            );

            harness
                .edit_root_widget(|mut area| {
                    area.insert_prop(ContentColor::new(palette::css::BROWN));
                })
                .unwrap();

            let with_updated_brush = harness.render().unwrap();

            // Hack: If we are using `SKIP_RENDER_TESTS`, the output image is a 1x1 white pixel
            // This means that the not equal comparison won't work, so we skip it.
            if !std::env::var("SKIP_RENDER_TESTS").is_ok_and(|it| !it.is_empty()) {
                // We don't use assert_eq because we don't want rich assert
                assert!(
                    base_target != with_updated_brush,
                    "Updating the brush should have a visible change"
                );
            }
        };
    }

    #[test]
    fn insert_newline_behavior() {
        #[derive(Debug)]
        struct Scenario {
            insert_newline: InsertNewline,
            key: Key,
            modifiers: Modifiers,
            expect_text_entered_event: bool,
        }
        let scenarios = vec![
            Scenario {
                insert_newline: InsertNewline::OnEnter,
                key: Key::Named(NamedKey::Enter),
                modifiers: Modifiers::default(),
                expect_text_entered_event: false,
            },
            Scenario {
                insert_newline: InsertNewline::OnShiftEnter,
                key: Key::Named(NamedKey::Enter),
                modifiers: Modifiers::default(),
                expect_text_entered_event: true,
            },
            Scenario {
                insert_newline: InsertNewline::OnShiftEnter,
                key: Key::Named(NamedKey::Enter),
                modifiers: Modifiers::SHIFT,
                expect_text_entered_event: false,
            },
            Scenario {
                insert_newline: InsertNewline::Never,
                key: Key::Named(NamedKey::Enter),
                modifiers: Modifiers::default(),
                expect_text_entered_event: true,
            },
            Scenario {
                insert_newline: InsertNewline::Never,
                key: Key::Named(NamedKey::Enter),
                modifiers: Modifiers::SHIFT,
                expect_text_entered_event: true,
            },
        ];
        for scenario in scenarios {
            let area = NewWidget::new(
                TextArea::new_editable("hello world").with_insert_newline(scenario.insert_newline),
            );

            let mut harness = TestHarness::create(test_property_set(), area);
            let text_id = harness.root_id();

            harness.focus_on(Some(text_id));
            harness.process_text_event(&TextEvent::Keyboard(KeyboardEvent {
                key: scenario.key,
                modifiers: scenario.modifiers,
                ..Default::default()
            }));

            let area = harness.root_widget().unwrap();
            let text = area.text().to_string();
            let (action, widget_id) = harness.pop_action::<TextAction>().unwrap().unwrap();
            assert_eq!(widget_id, text_id);

            // Check that only the one action was emitted so we don't miss an error case
            // where Entered _and_ Changed actions are emitted
            assert!(harness.pop_action_erased().is_none());

            if scenario.expect_text_entered_event {
                assert_eq!(action, TextAction::Entered("hello world".to_string()));
                assert_eq!(text, "hello world");
            } else {
                assert_eq!(action, TextAction::Changed("\nhello world".to_string()));
                assert_eq!(text, "\nhello world");
            }
        }
    }

    #[test]
    fn escape_emits_cancelled() {
        let area = NewWidget::new(TextArea::new_editable("hello world"));

        let mut harness = TestHarness::create(test_property_set(), area);
        let text_id = harness.root_id();

        harness.focus_on(Some(text_id));
        harness.process_text_event(&TextEvent::Keyboard(KeyboardEvent {
            key: Key::Named(NamedKey::Escape),
            modifiers: Modifiers::default(),
            ..Default::default()
        }));

        let area = harness.root_widget().unwrap();
        let text = area.text().to_string();
        let (action, widget_id) = harness.pop_action::<TextAction>().unwrap().unwrap();
        assert_eq!(widget_id, text_id);
        assert_eq!(action, TextAction::Cancelled);
        assert!(harness.pop_action_erased().is_none());
        assert_eq!(text, "hello world");
    }

    #[test]
    fn mouse_selection() {
        let area = NewWidget::new(TextArea::new_editable("hello world"));

        let mut harness = TestHarness::create(test_property_set(), area);
        let area_id = harness.root_id();

        assert_render_snapshot!(harness, "text_area_no_selection");

        let (start, end) = {
            let node = harness
                .access_node(area_id)
                .expect("node for text_area should exist");

            let point_at = |index| {
                let position = node
                    .text_position_from_global_usv_index(index)
                    .expect("character index out of bounds");
                let boxes = position.to_degenerate_range().bounding_boxes();
                let caret = boxes.first().expect("missing box for position");
                (caret.x0.midpoint(caret.x1), caret.y0.midpoint(caret.y1))
            };

            // selecting "llo w"
            (point_at(2), point_at(7))
        };

        harness.mouse_move(start);
        harness.mouse_button_press(Some(PointerButton::Primary));
        harness.mouse_move(end);
        harness.mouse_button_release(Some(PointerButton::Primary));

        assert_render_snapshot!(harness, "text_area_selection");
    }

    #[test]
    fn composing_key_before_preedit_does_not_insert_or_submit() {
        use crate::core::keyboard::{Code, KeyState, KeyboardEvent};
        let area = NewWidget::new(TextArea::new_editable("old"));
        let mut harness = TestHarness::create(test_property_set(), area);
        harness.focus_on(Some(harness.root_id()));
        for (key, code) in [
            (Key::Character("x".into()), Code::KeyX),
            (Key::Named(NamedKey::Enter), Code::Enter),
            (Key::Named(NamedKey::Escape), Code::Escape),
        ] {
            harness.process_text_event(&TextEvent::Keyboard(KeyboardEvent {
                key,
                code,
                state: KeyState::Down,
                is_composing: true,
                ..Default::default()
            }));
        }
        assert_eq!(
            harness.root_widget().unwrap().text(),
            "old",
            "composing key is not committed text"
        );
        assert!(
            harness.pop_action_erased().is_none(),
            "composing Enter/Escape cannot submit or cancel editor"
        );
        harness.process_text_event(&TextEvent::Ime(Ime::Commit("確定".into())));
        assert!(
            harness.pop_action::<TextAction>().unwrap().is_some(),
            "IME commit is still delivered"
        );
    }

    #[test]
    fn ime_commit_replaces_preedit_and_notifies_once() {
        let area = NewWidget::new(TextArea::new_editable("[old]"));
        let mut harness = TestHarness::create(test_property_set(), area);
        let id = harness.root_id();
        harness.focus_on(Some(id));
        harness
            .edit_root_widget(|mut area| TextArea::select_text(&mut area, "old"))
            .unwrap();

        harness.process_text_event(&TextEvent::Ime(Ime::Preedit("にほん".into(), Some((3, 6)))));
        assert!(harness.root_widget().unwrap().editor.is_composing());
        assert_eq!(harness.root_widget().unwrap().text(), "[old]");
        assert!(harness.pop_action_erased().is_none());
        harness.process_text_event(&TextEvent::Ime(Ime::Preedit("日本".into(), Some((1, 99)))));
        assert!(harness.pop_action_erased().is_none());
        harness.process_text_event(&TextEvent::Ime(Ime::Commit("日本語".into())));
        assert_eq!(
            harness.root_widget().unwrap().text().to_string(),
            "[日本語]"
        );
        assert!(!harness.root_widget().unwrap().editor.is_composing());
        assert_eq!(
            harness.pop_action::<TextAction>().unwrap(),
            Some((TextAction::Changed("[日本語]".into()), id))
        );
        assert!(harness.pop_action_erased().is_none());

        // Use ASCII for the selected text so the test does not depend on a
        // CJK font being available on the test machine.
        harness
            .edit_root_widget(|mut area| {
                TextArea::reset_text(&mut area, "[old]");
                TextArea::select_text(&mut area, "old");
            })
            .unwrap();
        assert_eq!(
            harness.root_widget().unwrap().editor.selected_text(),
            Some("old")
        );
        harness.process_text_event(&TextEvent::preedit("仮".into()));
        assert_eq!(harness.root_widget().unwrap().text(), "[old]");
        harness.process_text_event(&TextEvent::Ime(Ime::Disabled));
        assert_eq!(harness.root_widget().unwrap().text(), "[old]");
        assert_eq!(
            harness.root_widget().unwrap().editor.selected_text(),
            Some("old")
        );
        assert!(harness.pop_action_erased().is_none());
    }

    #[test]
    fn immutable_text_area_rejects_ime_paste_and_enter() {
        let area = NewWidget::new(TextArea::new_immutable("unchanged"));
        let mut harness = TestHarness::create(test_property_set(), area);
        // Explicit focus fallback allows a non-focusable widget to receive input.
        harness.set_focus_fallback(Some(harness.root_id()));
        for event in [
            TextEvent::preedit("仮".into()),
            TextEvent::Ime(Ime::Commit("確定".into())),
            TextEvent::ClipboardPaste("paste".into()),
            TextEvent::key_down(Key::Named(NamedKey::Enter)),
        ] {
            assert_eq!(harness.process_text_event(&event), crate::core::Handled::No);
        }
        assert_eq!(
            harness.root_widget().unwrap().text().to_string(),
            "unchanged"
        );
        assert!(harness.pop_action_erased().is_none());
    }

    #[test]
    fn text_paste() {
        let area = NewWidget::new(TextArea::new_editable("[Initial]"));
        let mut harness = TestHarness::create(test_property_set(), area);
        let area_id = harness.root_id();

        let modifiers = if cfg!(target_os = "macos") {
            Modifiers::META
        } else {
            Modifiers::CONTROL
        };

        harness.focus_on(Some(area_id));
        harness
            .edit_root_widget(|mut area| {
                TextArea::select_text(&mut area, "Initial");
            })
            .unwrap();

        harness.process_text_event(&TextEvent::Keyboard(KeyboardEvent {
            state: KeyState::Down,
            key: Key::Character("c".into()),
            modifiers,
            ..Default::default()
        }));
        assert_eq!(harness.clipboard_contents(), "Initial");
        assert_eq!(
            harness.root_widget().unwrap().text().to_string(),
            "[Initial]"
        );
        assert!(harness.pop_action_erased().is_none());

        harness.process_text_event(&TextEvent::ClipboardPaste("<PASTED>".into()));

        // shows [<PASTED>] replacing "Initial"
        assert_eq!(
            harness.root_widget().unwrap().text().to_string(),
            "[<PASTED>]"
        );
        assert_eq!(
            harness.pop_action::<TextAction>().unwrap(),
            Some((TextAction::Changed("[<PASTED>]".into()), area_id)),
        );
    }
}
