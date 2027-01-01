//! A text field: GPUI has no text input of its own, so this draws one.
//!
//! [`Line`] holds the text and says what each key does. This module gives it
//! a window: focus, key bindings, the mouse, the clipboard, the platform's
//! input methods, and the shaped text with a caret. A text area wraps its
//! text and grows with it. A password draws dots.

use std::ops::Range;

use autumn_view::{Format, View};
use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, GlobalElementId,
    InspectorElementId, IntoElement, KeyBinding, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, Role, SharedString, Style,
    Styled, TextRun, TextStyle, UTF16Selection, UnderlineStyle, Window, WrappedLine, div, fill,
    point, prelude::*, px, relative, rgb, rgba, size,
};

use crate::controls::description;
use crate::edit::{Line, Move, dots, from_dots, to_dots};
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
            Up,
            Down,
            Home,
            End,
            SelectLeft,
            SelectRight,
            SelectUp,
            SelectDown,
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
        KeyBinding::new("up", keys::Up, on),
        KeyBinding::new("down", keys::Down, on),
        KeyBinding::new("home", keys::Home, on),
        KeyBinding::new("end", keys::End, on),
        KeyBinding::new("shift-left", keys::SelectLeft, on),
        KeyBinding::new("shift-right", keys::SelectRight, on),
        KeyBinding::new("shift-up", keys::SelectUp, on),
        KeyBinding::new("shift-down", keys::SelectDown, on),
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
    /// The user pressed Enter in one line of text.
    Submit,
}

/// One text field.
pub struct Field {
    line: Line,
    format: Format,
    label: SharedString,
    /// Whether it is required, then the error or the hint.
    description: Option<SharedString>,
    invalid: bool,
    /// What the client says of the text, over what the tree says.
    warning: Option<SharedString>,
    theme: Theme,
    focus: FocusHandle,
    dragging: bool,
    /// The text as last drawn, and where: a click is measured against it.
    drawn: Option<(Shaped, Bounds<Pixels>)>,
}

impl EventEmitter<FieldEvent> for Field {}

impl Field {
    /// An empty field. [`Self::show`] fills it.
    pub fn new(theme: Theme, cx: &Context<Self>) -> Self {
        Self {
            line: Line::default(),
            format: Format::Line,
            label: SharedString::default(),
            description: None,
            invalid: false,
            warning: None,
            theme,
            focus: cx.focus_handle().tab_stop(true),
            dragging: false,
            drawn: None,
        }
    }

    /// Show what the tree says of `input`: the label, the error, and the text
    /// unless the field already holds it, so the caret stays put.
    pub fn show(&mut self, input: &View, cx: &mut Context<Self>) {
        let View::Input {
            label,
            format,
            value,
            hint,
            required,
            error,
            ..
        } = input
        else {
            return;
        };
        self.label = SharedString::from(label.clone());
        let note = error.as_deref().or(hint.as_deref());
        self.description = description(*required, note).map(SharedString::from);
        self.invalid = error.is_some();
        self.warning = None;
        if self.format != *format || self.line.text() != value {
            self.format = *format;
            self.line = Line::new(value, *format);
        }
        cx.notify();
    }

    /// Mark the text as wrong for `warning`, or take that back.
    pub fn warn(&mut self, warning: Option<&'static str>, cx: &mut Context<Self>) {
        self.warning = description(true, warning)
            .filter(|_| warning.is_some())
            .map(SharedString::from);
        cx.notify();
    }

    const fn secret(&self) -> bool {
        matches!(self.format, Format::Password)
    }

    /// The text as drawn.
    fn shown(&self) -> SharedString {
        if self.secret() {
            dots(self.line.text()).into()
        } else {
            self.line.text().to_owned().into()
        }
    }

    /// An offset in the text as an offset in what is drawn.
    fn to_shown(&self, at: usize) -> usize {
        if self.secret() {
            to_dots(self.line.text(), at)
        } else {
            at
        }
    }

    fn range_to_shown(&self, range: &Range<usize>) -> Range<usize> {
        self.to_shown(range.start)..self.to_shown(range.end)
    }

    /// Move the caret a line up or down, as the text is drawn. Past the first
    /// or the last line it goes to the start or the end.
    fn vertical(&mut self, down: bool, select: bool, window: &Window, cx: &mut Context<Self>) {
        let Some((shaped, _)) = &self.drawn else {
            return;
        };
        let from = shaped.position(self.to_shown(self.line.caret()));
        let step = if down { shaped.height } else { -shaped.height };
        // The middle of the line, so rounding does not pick another one.
        let y = from.y + step + shaped.height / 2.0;
        let at = if y < px(0.0) {
            0
        } else if y > shaped.bottom() {
            self.line.text().len()
        } else {
            shaped.index(point(from.x, y))
        };
        self.edit(window, cx, |line| line.place(at, select));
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
        if !selected.is_empty() && !self.secret() {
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
        let at = self
            .drawn
            .as_ref()
            .map_or(0, |(shaped, bounds)| shaped.index(position - bounds.origin));
        if self.secret() {
            from_dots(self.line.text(), at)
        } else {
            at
        }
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
        if self.secret() {
            return None;
        }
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
        let (shaped, _) = self.drawn.as_ref()?;
        let range = self.range_to_shown(&self.line.range_from_utf16(&range));
        shaped.spans(bounds, &range).into_iter().next()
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

/// The text of a field, shaped: one entry for each line break, each wrapped
/// to the width of a text area.
struct Shaped {
    lines: Vec<ShapedPart>,
    /// The height of one line.
    height: Pixels,
}

struct ShapedPart {
    /// Where the part starts in the text, and how far down it is drawn.
    start: usize,
    top: Pixels,
    line: WrappedLine,
}

impl ShapedPart {
    fn bottom(&self, height: Pixels) -> Pixels {
        self.top + self.line.size(height).height
    }
}

impl Shaped {
    /// Shape what `field` shows in `style`, with lines `height` high. A text
    /// area wraps at `width`.
    fn new(
        field: &Field,
        width: Pixels,
        style: &TextStyle,
        height: Pixels,
        window: &Window,
    ) -> Self {
        let text = field.shown();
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
        let marked = field.range_to_shown(&field.line.marked().unwrap_or(0..0));
        let runs: Vec<TextRun> = [
            run(marked.start, false),
            run(marked.len(), true),
            run(text.len() - marked.end, false),
        ]
        .into_iter()
        .filter(|run| run.len > 0)
        .collect();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let wrap = field.format.is_multiline().then_some(width);
        let shaped = window
            .text_system()
            .shape_text(text, font_size, &runs, wrap, None)
            .map_or_else(
                |err| {
                    eprintln!("a text field did not draw: {err:#}");
                    Vec::new()
                },
                |lines| lines.into_iter().collect(),
            );
        let (mut start, mut top) = (0, px(0.0));
        let lines = shaped
            .into_iter()
            .map(|line| {
                let part = ShapedPart { start, top, line };
                start += part.line.len() + 1;
                top = part.bottom(height);
                part
            })
            .collect();
        Self { lines, height }
    }

    fn bottom(&self) -> Pixels {
        self.lines
            .last()
            .map_or(self.height, |part| part.bottom(self.height))
    }

    /// Where the character at `index` is, from the top left.
    fn position(&self, index: usize) -> Point<Pixels> {
        self.lines
            .iter()
            .rfind(|part| part.start <= index)
            .and_then(|part| {
                let at = (index - part.start).min(part.line.len());
                let at = part.line.position_for_index(at, self.height)?;
                Some(point(at.x, at.y + part.top))
            })
            .unwrap_or_default()
    }

    /// The offset of the character nearest to `at`.
    fn index(&self, at: Point<Pixels>) -> usize {
        let y = at.y.max(px(0.0));
        let part = self
            .lines
            .iter()
            .find(|part| y < part.bottom(self.height))
            .or_else(|| self.lines.last());
        part.map_or(0, |part| {
            // A part is at least one line high, so this stays inside it.
            let last = part.bottom(self.height) - part.top - self.height / 2.0;
            let inside = point(at.x, (y - part.top).min(last));
            let (Ok(at) | Err(at)) = part.line.closest_index_for_position(inside, self.height);
            part.start + at
        })
    }

    /// The boxes around `range`, one for each line it touches.
    fn spans(&self, bounds: Bounds<Pixels>, range: &Range<usize>) -> Vec<Bounds<Pixels>> {
        let (from, to) = (self.position(range.start), self.position(range.end));
        let mut spans = Vec::new();
        let mut y = from.y;
        while y <= to.y {
            let left = if y <= from.y { from.x } else { px(0.0) };
            let last = y + self.height > to.y;
            let right = if last { to.x } else { bounds.size.width };
            spans.push(Bounds::from_corners(
                bounds.origin + point(left, y),
                bounds.origin + point(right, y + self.height),
            ));
            y += self.height;
        }
        spans
    }
}

/// The field's text, its selection and its caret.
struct Text(Entity<Field>);

/// What [`Text`] draws in a frame.
struct Drawn {
    shaped: Shaped,
    origin: Point<Pixels>,
    marks: Vec<PaintQuad>,
    selected: bool,
}

impl Element for Text {
    type RequestLayoutState = ();
    type PrepaintState = Option<Drawn>;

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
        if !self.0.read(cx).format.is_multiline() {
            style.size.height = window.line_height().into();
            return (window.request_layout(style, [], cx), ());
        }
        // A text area is as high as its text, and at least [`AREA_LINES`].
        // It is measured outside the field's box, where the style is another.
        let field = self.0.clone();
        let (text, line) = (window.text_style(), window.line_height());
        let id = window.request_measured_layout(style, move |known, space, window, cx| {
            let width = known.width.unwrap_or(match space.width {
                AvailableSpace::Definite(width) => width,
                AvailableSpace::MinContent | AvailableSpace::MaxContent => px(0.0),
            });
            let least = line * AREA_LINES;
            let height = if width > px(0.0) {
                Shaped::new(field.read(cx), width, &text, line, window).bottom()
            } else {
                least
            };
            size(width, height.max(least))
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Drawn> {
        let field = self.0.read(cx);
        let (style, line) = (window.text_style(), window.line_height());
        let shaped = Shaped::new(field, bounds.size.width, &style, line, window);
        let caret = shaped.position(field.to_shown(field.line.caret()));

        // One line wider than the field scrolls, so the caret is in view.
        let over = if field.format.is_multiline() {
            px(0.0)
        } else {
            (caret.x + px(CARET_PX) - bounds.size.width).max(px(0.0))
        };
        let origin = point(bounds.left() - over, bounds.top());
        let selection = field.line.selection();
        let selected = !selection.is_empty();
        let marks = if selected {
            let color = rgba((field.theme.primary << 8) | 0x40);
            shaped
                .spans(
                    Bounds::new(origin, bounds.size),
                    &field.range_to_shown(&selection),
                )
                .into_iter()
                .map(|span| fill(span, color))
                .collect()
        } else {
            let caret = Bounds::new(origin + caret, size(px(CARET_PX), shaped.height));
            vec![fill(caret, rgb(field.theme.text))]
        };
        Some(Drawn {
            shaped,
            origin,
            marks,
            selected,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        drawn: &mut Option<Drawn>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(drawn) = drawn.take() else {
            return;
        };
        let focus = self.0.read(cx).focus.clone();
        let at = Bounds::new(drawn.origin, bounds.size);
        window.handle_input(&focus, ElementInputHandler::new(at, self.0.clone()), cx);
        if drawn.selected || focus.is_focused(window) {
            for mark in drawn.marks {
                window.paint_quad(mark);
            }
        }
        for part in &drawn.shaped.lines {
            let origin = drawn.origin + point(px(0.0), part.top);
            let height = drawn.shaped.height;
            let align = gpui::TextAlign::Left;
            if let Err(err) = part.line.paint(origin, height, align, None, window, cx) {
                eprintln!("a text field did not draw: {err:#}");
            }
        }
        self.0
            .update(cx, |field, _| field.drawn = Some((drawn.shaped, at)));
    }
}

/// The least lines a text area shows, as `rows` on the web.
const AREA_LINES: f32 = 5.0;

/// What a screen reader calls a field of `format`.
const fn role(format: Format) -> Role {
    match format {
        Format::Line => Role::TextInput,
        Format::Area | Format::Code => Role::MultilineTextInput,
        Format::Password => Role::PasswordInput,
        Format::Integer | Format::Decimal => Role::NumberInput,
        Format::Date => Role::DateInput,
        Format::DateTime => Role::DateTimeInput,
    }
}

/// How wide the caret is.
const CARET_PX: f32 = 1.5;

impl Render for Field {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.theme;
        let (edge, ring) = if self.invalid || self.warning.is_some() {
            (t.danger, t.danger_hover)
        } else {
            (t.control_border, t.primary)
        };
        let empty = self.line.text().is_empty();
        let pattern = self.format.pattern().filter(|_| empty);
        let mono = t.mono.clone().filter(|_| self.format == Format::Code);
        div()
            .id("field")
            .role(role(self.format))
            .aria_label(self.label.clone())
            .aria_value(self.shown())
            .when_some(
                self.warning.clone().or_else(|| self.description.clone()),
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
                if !f.line.selected().is_empty() && !f.secret() {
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
            .on_action(cx.listener(|f, _: &keys::Enter, w, cx| {
                if f.format.is_multiline() {
                    f.edit(w, cx, |line| {
                        line.insert(None, "\n");
                    });
                } else {
                    cx.emit(FieldEvent::Submit);
                }
            }))
            .on_action(cx.listener(|f, _: &keys::Up, w, cx| f.vertical(false, false, w, cx)))
            .on_action(cx.listener(|f, _: &keys::Down, w, cx| f.vertical(true, false, w, cx)))
            .on_action(cx.listener(|f, _: &keys::SelectUp, w, cx| f.vertical(false, true, w, cx)))
            .on_action(cx.listener(|f, _: &keys::SelectDown, w, cx| f.vertical(true, true, w, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .w_full()
            .map(|d| {
                if self.format.is_multiline() {
                    d.py(px(space(autumn_view::Space::Sm)))
                } else {
                    d.h(px(
                        space(autumn_view::Space::Xl) + space(autumn_view::Space::Sm)
                    ))
                }
            })
            .flex()
            .items_center()
            .px(px(PAD_X))
            .bg(rgb(t.surface))
            .border_1()
            .border_color(rgb(edge))
            .rounded(px(t.radius))
            .focus(move |s| s.border_color(rgb(ring)))
            .text_size(px(t.font_sm))
            .when_some(mono, Styled::font_family)
            .text_color(rgb(t.text))
            .child(
                div()
                    .relative()
                    .w_full()
                    .overflow_hidden()
                    .children(pattern.map(|pattern| {
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .text_color(rgb(t.text_muted))
                            .child(pattern)
                    }))
                    .child(Text(cx.entity())),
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
        assert_eq!(key_bindings().len(), 20);
    }
}
