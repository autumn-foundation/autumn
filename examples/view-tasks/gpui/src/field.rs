//! A text field: GPUI has no text input of its own, so this draws one.
//!
//! [`Line`] holds the text and says what each key does. This module gives it
//! a window: focus, key bindings, the mouse, the clipboard, the platform's
//! input methods, and one shaped line with a caret.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, GlobalElementId, InspectorElementId,
    IntoElement, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PaintQuad, Pixels, Point, Render, Role, ShapedLine, SharedString, Style, TextRun,
    UTF16Selection, UnderlineStyle, Window, div, fill, point, prelude::*, px, relative, rgb, rgba,
    size,
};

use crate::edit::{Line, Move};
use crate::theme::{REM_PX, Theme, space};

mod keys {
    // GPUI's `actions!` derives `PartialEq` without `Eq` on the unit structs
    // it generates.
    #![allow(clippy::derive_partial_eq_without_eq)]
    gpui::actions!(
        text_field,
        [
            Backspace,
            Delete,
            Left,
            Right,
            Home,
            End,
            SelectLeft,
            SelectRight,
            SelectHome,
            SelectEnd,
            SelectAll,
            Copy,
            Cut,
            Paste,
            Enter
        ]
    );
}

/// The key context the bindings below apply in.
const CONTEXT: &str = "TextField";

/// A shortcut with Command on macOS and Control elsewhere. `KeyBinding::new`
/// takes no `secondary-` prefix and panics on it.
macro_rules! shortcut {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

/// The keys a field takes while it has the focus.
#[must_use]
pub fn key_bindings() -> Vec<KeyBinding> {
    let on = Some(CONTEXT);
    vec![
        KeyBinding::new("backspace", keys::Backspace, on),
        KeyBinding::new("shift-backspace", keys::Backspace, on),
        KeyBinding::new("delete", keys::Delete, on),
        KeyBinding::new("left", keys::Left, on),
        KeyBinding::new("right", keys::Right, on),
        KeyBinding::new("home", keys::Home, on),
        KeyBinding::new("end", keys::End, on),
        KeyBinding::new("shift-left", keys::SelectLeft, on),
        KeyBinding::new("shift-right", keys::SelectRight, on),
        KeyBinding::new("shift-home", keys::SelectHome, on),
        KeyBinding::new("shift-end", keys::SelectEnd, on),
        KeyBinding::new(shortcut!("a"), keys::SelectAll, on),
        KeyBinding::new(shortcut!("c"), keys::Copy, on),
        KeyBinding::new(shortcut!("x"), keys::Cut, on),
        KeyBinding::new(shortcut!("v"), keys::Paste, on),
        KeyBinding::new("enter", keys::Enter, on),
    ]
}

/// What a field tells the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldEvent {
    /// The user changed the text.
    Changed(String),
    /// The user pressed Enter.
    Submit,
}

/// One text field.
pub struct Field {
    line: Line,
    label: SharedString,
    error: Option<SharedString>,
    theme: Theme,
    focus: FocusHandle,
    dragging: bool,
    /// The line as last drawn, and where: a click is measured against it.
    drawn: Option<(ShapedLine, Bounds<Pixels>)>,
}

impl EventEmitter<FieldEvent> for Field {}

impl Field {
    /// A field that holds `text`.
    pub fn new(text: &str, theme: Theme, cx: &Context<Self>) -> Self {
        Self {
            line: Line::new(text),
            label: SharedString::default(),
            error: None,
            theme,
            focus: cx.focus_handle().tab_stop(true),
            dragging: false,
            drawn: None,
        }
    }

    /// Show what the server's tree says: the label, the error, and `text`
    /// unless the field already holds it, so the caret stays put.
    pub fn show(&mut self, label: &str, error: Option<&str>, text: &str, cx: &mut Context<Self>) {
        self.label = SharedString::from(label.to_owned());
        self.error = error.map(|error| SharedString::from(error.to_owned()));
        if self.line.text() != text {
            self.line = Line::new(text);
        }
        cx.notify();
    }

    /// What has the focus while the user types here.
    #[must_use]
    pub const fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Change the line, then say so if the text is new.
    fn edit(&mut self, window: &Window, cx: &mut Context<Self>, change: impl FnOnce(&mut Line)) {
        let before = self.line.text().to_owned();
        change(&mut self.line);
        if self.line.text() == before {
            window.notify_text_selection_changed(&self.focus);
        } else {
            window.notify_text_input_changed(&self.focus);
            cx.emit(FieldEvent::Changed(self.line.text().to_owned()));
        }
        cx.notify();
    }

    fn copy(&self, cx: &Context<Self>) {
        let selected = self.line.selected();
        if !selected.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(selected.to_owned()));
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.dragging = true;
        let at = self.offset_at(event.position);
        self.edit(window, cx, |line| line.place(at, event.modifiers.shift));
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.dragging {
            let at = self.offset_at(event.position);
            self.edit(window, cx, |line| line.place(at, true));
        }
    }

    const fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.dragging = false;
    }

    fn offset_at(&self, position: Point<Pixels>) -> usize {
        self.drawn.as_ref().map_or(0, |(line, bounds)| {
            line.closest_index_for_x(position.x - bounds.left())
        })
    }
}

impl EntityInputHandler for Field {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.line.range_from_utf16(&range);
        actual.replace(self.line.range_to_utf16(&range));
        self.line.text().get(range).map(str::to_owned)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.line.range_to_utf16(&self.line.selection()),
            reversed: self.line.reversed(),
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.line.range_from_utf16(&range);
        self.edit(window, cx, |line| {
            line.place(range.start, false);
            line.place(range.end, true);
        });
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.line.to_utf16(self.line.text().len()))
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.line
            .marked()
            .map(|range| self.line.range_to_utf16(&range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, Line::unmark);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|range| self.line.range_from_utf16(&range));
        self.edit(window, cx, |line| {
            line.insert(range, text);
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|range| self.line.range_from_utf16(&range));
        self.edit(window, cx, |line| line.compose(range, text, selected));
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, _) = self.drawn.as_ref()?;
        let range = self.line.range_from_utf16(&range);
        Some(span(line, bounds, &range))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.drawn.as_ref()?;
        Some(self.line.to_utf16(self.offset_at(point)))
    }
}

/// The box around `range` of `line`, drawn in `bounds`.
fn span(line: &ShapedLine, bounds: Bounds<Pixels>, range: &Range<usize>) -> Bounds<Pixels> {
    Bounds::from_corners(
        point(bounds.left() + line.x_for_index(range.start), bounds.top()),
        point(bounds.left() + line.x_for_index(range.end), bounds.bottom()),
    )
}

/// The field's line of text, its selection and its caret.
struct TextLine(Entity<Field>);

/// What [`TextLine`] draws in a frame.
struct Drawn {
    line: ShapedLine,
    origin: Point<Pixels>,
    mark: PaintQuad,
    selected: bool,
}

impl Element for TextLine {
    type RequestLayoutState = ();
    type PrepaintState = Drawn;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Drawn {
        let field = self.0.read(cx);
        let text = field.line.text().to_owned();
        let style = window.text_style();
        let run = |len: usize, composed: bool| TextRun {
            len,
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: composed.then(|| UnderlineStyle {
                color: Some(style.color),
                thickness: px(1.0),
                wavy: false,
            }),
            strikethrough: None,
        };
        let marked = field.line.marked().unwrap_or(0..0);
        let runs: Vec<TextRun> = [
            run(marked.start, false),
            run(marked.len(), true),
            run(text.len() - marked.end, false),
        ]
        .into_iter()
        .filter(|run| run.len > 0)
        .collect();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(text.into(), font_size, &runs, None);

        // Text wider than the field scrolls, so the caret is always in view.
        let caret = line.x_for_index(field.line.caret());
        let over = (caret + px(CARET_PX) - bounds.size.width).max(px(0.0));
        let origin = point(bounds.left() - over, bounds.top());
        let at = Bounds::new(origin, bounds.size);
        let selection = field.line.selection();
        let selected = !selection.is_empty();
        let mark = if selected {
            fill(
                span(&line, at, &selection),
                rgba((field.theme.primary << 8) | 0x40),
            )
        } else {
            fill(
                Bounds::new(
                    point(origin.x + caret, origin.y),
                    size(px(CARET_PX), bounds.size.height),
                ),
                rgb(field.theme.text),
            )
        };
        Drawn {
            line,
            origin,
            mark,
            selected,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        drawn: &mut Drawn,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.0.read(cx).focus.clone();
        let at = Bounds::new(drawn.origin, bounds.size);
        window.handle_input(&focus, ElementInputHandler::new(at, self.0.clone()), cx);
        if drawn.selected || focus.is_focused(window) {
            window.paint_quad(drawn.mark.clone());
        }
        let height = window.line_height();
        let painted = drawn.line.paint(
            drawn.origin,
            height,
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        );
        if let Err(err) = painted {
            eprintln!("a text field did not draw: {err:#}");
        }
        let line = drawn.line.clone();
        self.0.update(cx, |field, _| field.drawn = Some((line, at)));
    }
}

/// How wide the caret is.
const CARET_PX: f32 = 1.5;

impl Render for Field {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.theme;
        let (edge, ring) = if self.error.is_some() {
            (t.danger, t.danger_hover)
        } else {
            (t.control_border, t.primary)
        };
        div()
            .id("field")
            .role(Role::TextInput)
            .aria_label(self.label.clone())
            .aria_value(self.line.text().to_owned())
            .when_some(
                self.error.clone(),
                gpui::StatefulInteractiveElement::aria_description,
            )
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(|f, _: &keys::Backspace, w, cx| f.edit(w, cx, Line::backspace)))
            .on_action(cx.listener(|f, _: &keys::Delete, w, cx| f.edit(w, cx, Line::delete)))
            .on_action(cx.listener(|f, _: &keys::SelectAll, w, cx| f.edit(w, cx, Line::select_all)))
            .on_action(on_move::<keys::Left>(Move::Left, false, cx))
            .on_action(on_move::<keys::Right>(Move::Right, false, cx))
            .on_action(on_move::<keys::Home>(Move::Home, false, cx))
            .on_action(on_move::<keys::End>(Move::End, false, cx))
            .on_action(on_move::<keys::SelectLeft>(Move::Left, true, cx))
            .on_action(on_move::<keys::SelectRight>(Move::Right, true, cx))
            .on_action(on_move::<keys::SelectHome>(Move::Home, true, cx))
            .on_action(on_move::<keys::SelectEnd>(Move::End, true, cx))
            .on_action(cx.listener(|f, _: &keys::Copy, _, cx| f.copy(cx)))
            .on_action(cx.listener(|f, _: &keys::Cut, w, cx| {
                f.copy(cx);
                if !f.line.selected().is_empty() {
                    f.edit(w, cx, Line::backspace);
                }
            }))
            .on_action(cx.listener(|f, _: &keys::Paste, w, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    f.edit(w, cx, |line| {
                        line.insert(None, &text);
                    });
                }
            }))
            .on_action(cx.listener(|_, _: &keys::Enter, _, cx| cx.emit(FieldEvent::Submit)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .w_full()
            .h(px(
                space(autumn_view::Space::Xl) + space(autumn_view::Space::Sm)
            ))
            .flex()
            .items_center()
            .px(px(PAD_X))
            .bg(rgb(t.surface))
            .border_1()
            .border_color(rgb(edge))
            .rounded(px(t.radius))
            .focus(move |s| s.border_color(rgb(ring)))
            .text_size(px(t.font_sm))
            .text_color(rgb(t.text))
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .child(TextLine(cx.entity())),
            )
    }
}

/// `--space-3`, the horizontal padding of `.autumn-field__input`.
const PAD_X: f32 = 0.75 * REM_PX;

/// A handler for the action `A` that moves the caret.
fn on_move<A: gpui::Action>(
    to: Move,
    select: bool,
    cx: &Context<Field>,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    cx.listener(move |field, _: &A, window, cx| {
        field.edit(window, cx, |line| line.go(to, select));
    })
}

#[cfg(test)]
mod tests {
    use super::key_bindings;

    /// A key that GPUI cannot parse panics when the client starts.
    #[test]
    fn every_key_binding_parses() {
        assert_eq!(key_bindings().len(), 16);
    }
}
