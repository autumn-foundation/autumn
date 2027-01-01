//! A [`View`] drawn with GPUI elements: one function per node kind.
//!
//! Layout follows autumn-ui's `widgets.css` for the same widgets, so the web
//! and the native window read alike. Every color and size comes from
//! [`Theme`], which reads autumn-ui's token table.

use std::collections::HashSet;

use autumn_view::{Item, Key, Level, Space, TableRow, Tone, Variant, View, accessible_name};
use gpui::{
    AnyElement, ClickEvent, Context, Div, FocusHandle, FontWeight, Role, ScrollHandle,
    SharedString, Stateful, canvas, div, point, prelude::*, px, relative, rgb,
};

use crate::app::{Client, Fields};
use crate::columns;
use crate::theme::{REM_PX, Theme, space};

/// `--space-3`, 0.75 rem: the card header's bottom and the footer's
/// vertical padding. [`Space`] has no step for it.
const SPACE_3: f32 = 0.75 * REM_PX;

/// The narrowest a run of text in a row gets, 12 rem, before the controls
/// beside it move to a line of their own.
const TEXT_MIN_PX: f32 = 12.0 * REM_PX;

/// Move `run`, the controls gathered so far, into `parts` as one group. A
/// group that follows text sits at the right of its line.
fn push_run(parts: &mut Vec<AnyElement>, run: &mut Vec<AnyElement>, gap: f32, after_text: bool) {
    if run.is_empty() {
        return;
    }
    parts.push(
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(gap))
            .when(after_text, |d| d.ml_auto().justify_end())
            .children(run.drain(..))
            .into_any_element(),
    );
}

/// Whether `node` shows anything. One that does not takes no gap.
const fn is_drawn(node: &View) -> bool {
    !matches!(node, View::Refresh { .. })
}

/// What stays visible around the control with the focus: about one control,
/// so the submit button below the last one shows.
const REVEAL_PX: f32 = 56.0;

/// Draws one tree. It holds the theme and the context its click handlers
/// call back into.
#[derive(Clone, Copy)]
pub struct Painter<'a, 'b> {
    pub(crate) theme: &'a Theme,
    /// What the client keeps for each control of the tree.
    pub(crate) fields: &'a Fields,
    /// The details that are open.
    open: &'a HashSet<Key>,
    /// The select whose options show: its form and its name.
    pub(crate) choosing: Option<&'a (Key, Key)>,
    /// The required control that stopped a submit: its form and its name.
    pub(crate) missing: Option<&'a (Key, Key)>,
    /// What to scroll so that the control with the focus shows. `None` when
    /// the focus did not move.
    reveal: Option<&'a ScrollHandle>,
    /// Whether the nodes being drawn are in a table cell.
    in_cell: bool,
    /// The form around the nodes being drawn.
    pub(crate) form: Option<&'a Key>,
    pub(crate) cx: &'a Context<'b, Client>,
}

impl<'a, 'b> Painter<'a, 'b> {
    /// A painter for `client`'s window.
    pub const fn new(
        theme: &'a Theme,
        fields: &'a Fields,
        open: &'a HashSet<Key>,
        choosing: Option<&'a (Key, Key)>,
        cx: &'a Context<'b, Client>,
    ) -> Self {
        Self {
            theme,
            fields,
            open,
            choosing,
            missing: None,
            reveal: None,
            in_cell: false,
            form: None,
            cx,
        }
    }

    /// This painter, which also says that `missing` stopped a submit.
    pub const fn missing(mut self, missing: Option<&'a (Key, Key)>) -> Self {
        self.missing = missing;
        self
    }

    /// This painter, which also scrolls `scroll` to the control with the focus.
    pub const fn revealing(mut self, scroll: &'a ScrollHandle) -> Self {
        self.reveal = Some(scroll);
        self
    }

    /// `control`, scrolled into view when the focus has just moved to it.
    pub(crate) fn revealed(&self, focus: FocusHandle, control: AnyElement) -> AnyElement {
        let Some(scroll) = self.reveal.cloned() else {
            return control;
        };
        div()
            .relative()
            .child(control)
            .child(
                canvas(
                    move |bounds, window, _| {
                        if !focus.is_focused(window) {
                            return;
                        }
                        let view = scroll.bounds();
                        let by = nudge(
                            (bounds.top().into(), bounds.bottom().into()),
                            (view.top().into(), view.bottom().into()),
                        );
                        if by != 0.0 {
                            let offset = scroll.offset();
                            scroll.set_offset(point(offset.x, offset.y + px(by)));
                            // This frame is laid out, so the next one scrolls.
                            window.on_next_frame(|window, _| window.refresh());
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    }

    /// Draw `node`. `path` is its position in the tree: child indexes, or
    /// item keys inside a list, joined by `.`. It names the node's element,
    /// so GPUI keeps hover and focus state on the same node across frames,
    /// and a list item keeps its state when an item above it goes.
    pub fn view(&self, node: &'a View, path: &str) -> AnyElement {
        match node {
            View::Region { key, child } => self.region(key, child, path),
            View::Stack { gap, children } => self.stack(*gap, children, path),
            View::Row { gap, children } => self.row(*gap, children, path),
            View::Card {
                title,
                note,
                body,
                footer,
            } => self.card(title.as_deref(), note.as_deref(), body, footer, path),
            View::Heading { level, text } => self.heading(*level, text, path),
            View::Text { text, tone } => self.text(text, *tone),
            View::Button {
                label,
                about,
                variant,
                action,
                disabled,
            } => {
                let action = action.clone();
                let name = accessible_name(label, about.as_deref());
                self.button(label, name, *variant, *disabled, path, move |client, cx| {
                    client.run_action(&action, cx);
                })
            }
            View::Form { key, child, .. } => {
                let inside = Self {
                    form: Some(key),
                    ..*self
                };
                inside.form(key, child, path)
            }
            View::Input { .. } | View::Select { .. } | View::Checkbox { .. } => {
                self.control(node, path)
            }
            View::Submit {
                label,
                variant,
                disabled,
            } => {
                let form = self.form.cloned();
                self.button(
                    label,
                    label.clone(),
                    *variant,
                    *disabled,
                    path,
                    move |client, cx| {
                        if let Some(form) = &form {
                            client.submit(form, cx);
                        }
                    },
                )
            }
            View::Link {
                label,
                href,
                variant: None,
            } => self.link(label, href, path),
            View::Link {
                label,
                href,
                variant: Some(variant),
            } => {
                let href = href.clone();
                let (face, hover) = self.face(Role::Link, label, label.clone(), *variant, path);
                self.pressable(face, hover, move |client, cx| {
                    client.navigate(href.clone(), cx);
                })
            }
            View::List { key, items } => self.list(key, items, path),
            View::Table {
                key,
                columns,
                rows,
                empty,
            } => self.table(key, columns, rows, empty, path),
            View::Stat { label, value } => self.stat(label, value),
            View::Details {
                key,
                summary,
                child,
            } => self.details(key, summary, child, path),
            View::Refresh { .. } => div().into_any_element(),
            View::Empty { title, body } => self.empty(title, body),
            View::Raw { html } => self.raw(html.len(), path),
        }
    }

    fn children(&self, nodes: impl IntoIterator<Item = &'a View>, path: &str) -> Vec<AnyElement> {
        nodes
            .into_iter()
            .enumerate()
            .filter(|(_, node)| is_drawn(node))
            .map(|(i, node)| self.view(node, &format!("{path}.{i}")))
            .collect()
    }

    /// A region: a group named by its key. An outcome replaces its child.
    fn region(&self, key: &Key, child: &'a View, path: &str) -> AnyElement {
        div()
            .id(SharedString::from(format!("region-{key}")))
            .role(Role::Group)
            .flex()
            .flex_col()
            .child(self.view(child, &format!("{path}.0")))
            .into_any_element()
    }

    /// A form: a group named by its key.
    fn form(&self, key: &Key, child: &'a View, path: &str) -> AnyElement {
        div()
            .id(SharedString::from(format!("form-{key}")))
            .role(Role::Form)
            .flex()
            .flex_col()
            .child(self.view(child, &format!("{path}.0")))
            .into_any_element()
    }

    /// Children top to bottom.
    fn stack(&self, gap: Space, children: &'a [View], path: &str) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(space(gap)))
            .children(self.children(children, path))
            .into_any_element()
    }

    /// Children left to right, centered on one line.
    fn row(&self, gap: Space, children: &'a [View], path: &str) -> AnyElement {
        self.line(space(gap), children, path).into_any_element()
    }

    /// A line of children, `gap` pixels apart. Text and headings share the
    /// free space with inputs, each at least [`TEXT_MIN_PX`] wide. Each run of other
    /// children (buttons, links) stays together. When the line is too
    /// narrow for both, a run that follows text moves below it, to the
    /// right, instead of squeezing the text into a column of letters.
    fn line(&self, gap: f32, children: &'a [View], path: &str) -> Div {
        let mut parts = Vec::new();
        let mut run = Vec::new();
        let mut after_text = false;
        // With no control to make room for, text keeps its own width.
        let shares_line = children.iter().any(|node| {
            matches!(
                node,
                View::Button { .. }
                    | View::Link {
                        variant: Some(_),
                        ..
                    }
                    | View::Submit { .. }
                    | View::Input { .. }
                    | View::Select { .. }
            )
        });
        for (node, element) in children
            .iter()
            .filter(|node| is_drawn(node))
            .zip(self.children(children, path))
        {
            if matches!(
                node,
                View::Text { .. }
                    | View::Heading { .. }
                    | View::Input { .. }
                    | View::Select { .. }
                    | View::Details { .. }
            ) {
                push_run(&mut parts, &mut run, gap, after_text);
                parts.push(
                    div()
                        .map(|d| {
                            if shares_line {
                                d.flex_1().min_w(px(TEXT_MIN_PX))
                            } else {
                                d.flex_initial()
                            }
                        })
                        .child(element)
                        .into_any_element(),
                );
                after_text = shares_line;
            } else {
                run.push(element);
            }
        }
        push_run(&mut parts, &mut run, gap, after_text);
        // An input's label is above it, so what is beside the input lines up
        // with the bottom.
        let in_form = self.form.is_some();
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .map(|d| {
                if in_form {
                    d.items_end()
                } else {
                    d.items_center()
                }
            })
            .gap(px(gap))
            .children(parts)
    }

    /// A surface: a titled header, a body column and a footer row, as
    /// `.autumn-card` draws them.
    fn card(
        &self,
        title: Option<&str>,
        note: Option<&str>,
        body: &'a [View],
        footer: &'a [View],
        path: &str,
    ) -> AnyElement {
        let t = self.theme;
        let pad_x = px(space(Space::Lg));
        let title = title.map(|title| {
            div()
                .id(SharedString::from(format!("title-{path}")))
                .role(Role::Heading)
                .aria_level(2)
                .text_size(px(t.font_lg))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(t.text))
                .child(title.to_owned())
        });
        let note = note.map(|note| {
            div()
                .flex_none()
                .text_size(px(t.font_sm))
                .text_color(rgb(t.text_muted))
                .child(note.to_owned())
        });
        let header = (title.is_some() || note.is_some()).then(|| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(space(Space::Md)))
                .px(pad_x)
                .pt(px(space(Space::Md)))
                .pb(px(SPACE_3))
                .border_b_1()
                .border_color(rgb(t.border))
                .children(title)
                .children(note)
        });
        let footer = (!footer.is_empty()).then(|| {
            self.line(space(Space::Sm), footer, &format!("{path}.f"))
                .px(pad_x)
                .py(px(SPACE_3))
                .border_t_1()
                .border_color(rgb(t.border))
                .text_size(px(t.font_sm))
                .text_color(rgb(t.text_muted))
        });
        div()
            .flex()
            .flex_col()
            .bg(rgb(t.surface))
            .text_color(rgb(t.text))
            .border_1()
            .border_color(rgb(t.border))
            .rounded(px(t.radius))
            .shadow_sm()
            .children(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space(Space::Md)))
                    .p(pad_x)
                    .children(self.children(body, &format!("{path}.b"))),
            )
            .children(footer)
            .into_any_element()
    }

    /// A heading, sized by its level.
    fn heading(&self, level: Level, text: &str, path: &str) -> AnyElement {
        let number = match level {
            Level::H1 => 1,
            Level::H2 => 2,
            Level::H3 => 3,
        };
        div()
            .id(SharedString::from(format!("heading-{path}")))
            .role(Role::Heading)
            .aria_level(number)
            .text_size(px(level.rem() * REM_PX))
            .line_height(relative(1.25))
            .font_weight(FontWeight::BOLD)
            .text_color(rgb(self.theme.text))
            .child(text.to_owned())
            .into_any_element()
    }

    /// A run of text in its tone's color and weight.
    fn text(&self, text: &str, tone: Tone) -> AnyElement {
        div()
            .text_size(px(self.theme.font_md))
            .line_height(relative(1.5))
            .text_color(rgb(self.theme.tone(tone.color_token())))
            .when(tone == Tone::Strong, |d| {
                d.font_weight(FontWeight::SEMIBOLD)
            })
            .child(text.to_owned())
            .into_any_element()
    }

    /// Content under a summary that opens and closes it: a bordered box, or
    /// in a table cell plain text, as the web page has it.
    fn details(&self, key: &Key, summary: &str, child: &'a View, path: &str) -> AnyElement {
        let t = self.theme;
        let open = self.open.contains(key);
        let boxed = !self.in_cell;
        let ring = t.primary;
        let toggled = key.clone();
        let head = div()
            .id(SharedString::from(format!("summary-{key}")))
            .role(Role::Button)
            .aria_label(summary.to_owned())
            .aria_expanded(open)
            .focusable()
            .tab_stop(true)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(SPACE_3))
            .border_1()
            .border_color(gpui::transparent_black())
            .rounded(px(t.radius))
            .when(boxed, |d| {
                d.px(px(space(Space::Md)))
                    .py(px(SPACE_3))
                    .font_weight(FontWeight::MEDIUM)
            })
            .text_size(px(t.font_md))
            .line_height(relative(1.5))
            .text_color(rgb(t.text))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.surface_muted)))
            .focus_visible(move |s| s.border_color(rgb(ring)))
            .on_click(self.cx.listener(move |client, _: &ClickEvent, _, cx| {
                client.toggle(&toggled, cx);
            }))
            .child(div().flex_1().min_w_0().child(summary.to_owned()))
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(t.text_muted))
                    .child(if open { "−" } else { "+" }),
            );
        div()
            .flex()
            .flex_col()
            .when(boxed, |d| {
                d.bg(rgb(t.surface))
                    .border_1()
                    .border_color(rgb(t.border))
                    .rounded(px(t.radius))
            })
            .child(head)
            .when(open, |d| {
                d.child(
                    div()
                        .map(|d| {
                            if boxed {
                                d.px(px(space(Space::Md))).pb(px(space(Space::Md)))
                            } else {
                                d.pt(px(space(Space::Sm)))
                            }
                        })
                        .child(self.view(child, &format!("{path}.0"))),
                )
            })
            .into_any_element()
    }

    /// A button, colored as `.autumn-button--<variant>`, that a screen reader
    /// calls `name`. A press runs `press`. A disabled button is dimmed and has no handler.
    fn button(
        &self,
        label: &str,
        name: String,
        variant: Variant,
        disabled: bool,
        path: &str,
        press: impl Fn(&mut Client, &mut Context<Client>) + 'static,
    ) -> AnyElement {
        let (face, hover) = self.face(Role::Button, label, name, variant, path);
        if disabled {
            return face.opacity(0.5).cursor_not_allowed().into_any_element();
        }
        self.pressable(face, hover, press)
    }

    /// The look of a button, and its fill under the pointer.
    fn face(
        &self,
        role: Role,
        label: &str,
        name: String,
        variant: Variant,
        path: &str,
    ) -> (Stateful<Div>, u32) {
        let t = self.theme;
        let (bg, fg, border, hover) = match variant {
            Variant::Primary => (Some(t.primary), t.on_primary, None, t.primary_hover),
            Variant::Secondary => (
                Some(t.surface),
                t.text,
                Some(t.control_border),
                t.surface_muted,
            ),
            Variant::Ghost => (None, t.text, None, t.surface_muted),
            Variant::Destructive => (Some(t.danger), t.on_danger, None, t.danger_hover),
        };
        let face = div()
            .id(SharedString::from(format!("button-{path}")))
            .role(role)
            .aria_label(name)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(space(Space::Xl) + space(Space::Sm)))
            .px(px(space(Space::Md)))
            .rounded(px(t.radius))
            .border_1()
            .map(|d| match border.or(bg) {
                Some(edge) => d.border_color(rgb(edge)),
                None => d.border_color(gpui::transparent_black()),
            })
            .when_some(bg, |d, bg| d.bg(rgb(bg)))
            .text_color(rgb(fg))
            .text_size(px(t.font_sm))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .child(label.to_owned());
        (face, hover)
    }

    /// `face` as something a user can press.
    fn pressable(
        &self,
        face: Stateful<Div>,
        hover: u32,
        press: impl Fn(&mut Client, &mut Context<Client>) + 'static,
    ) -> AnyElement {
        let ring = self.theme.text;
        face.focusable()
            .tab_stop(true)
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(hover)))
            .active(|s| s.opacity(0.85))
            .focus_visible(move |s| s.border_color(rgb(ring)))
            .on_click(self.cx.listener(move |client, _: &ClickEvent, _, cx| {
                press(client, cx);
            }))
            .into_any_element()
    }

    /// A link: underlined primary text. A press opens the screen at `href`.
    fn link(&self, label: &str, href: &str, path: &str) -> AnyElement {
        let t = self.theme;
        let href = href.to_owned();
        let hover = t.primary_hover;
        div()
            .id(SharedString::from(format!("link-{path}")))
            .role(Role::Link)
            .aria_label(label.to_owned())
            .flex_none()
            .focusable()
            .tab_stop(true)
            .text_size(px(t.font_md))
            .text_color(rgb(t.primary))
            .underline()
            .cursor_pointer()
            .hover(move |s| s.text_color(rgb(hover)))
            .focus_visible(move |s| s.text_color(rgb(hover)))
            .on_click(self.cx.listener(move |client, _: &ClickEvent, _, cx| {
                client.navigate(href.clone(), cx);
            }))
            .child(label.to_owned())
            .into_any_element()
    }

    /// A keyed list: items top to bottom, a rule between each pair.
    fn list(&self, key: &Key, items: &'a [Item], path: &str) -> AnyElement {
        let t = self.theme;
        let count = items.len();
        div()
            .id(SharedString::from(format!("list-{key}")))
            .role(Role::List)
            .flex()
            .flex_col()
            .children(items.iter().enumerate().map(|(i, item)| {
                div()
                    .id(SharedString::from(format!("item-{key}-{}", item.key)))
                    .role(Role::ListItem)
                    .aria_position_in_set(i + 1)
                    .aria_size_of_set(count)
                    .py(px(space(Space::Sm)))
                    .when(i > 0, |d| d.border_t_1().border_color(rgb(t.border)))
                    .child(self.view(&item.view, &format!("{path}.{}", item.key)))
            }))
            .into_any_element()
    }

    /// A table: muted headers, a rule below each row, and columns sized by
    /// [`columns::shares`].
    fn table(
        &self,
        key: &Key,
        columns: &[String],
        rows: &'a [TableRow],
        empty: &str,
        path: &str,
    ) -> AnyElement {
        let t = self.theme;
        let line = || {
            div()
                .flex()
                .flex_row()
                .border_b_1()
                .border_color(rgb(t.border))
                .text_size(px(t.font_sm))
        };
        let shares = columns::shares(columns, rows);
        let inside = Self {
            in_cell: true,
            ..*self
        };
        let cell = |i: usize| {
            div()
                .w(relative(shares[i]))
                .min_w_0()
                .p(px(space(Space::Sm)))
        };
        let id = |part: String| SharedString::from(format!("table-{key}-{part}"));
        div()
            .id(SharedString::from(format!("table-{key}")))
            .role(Role::Table)
            .flex()
            .flex_col()
            .w_full()
            .child(line().id(id("head".to_owned())).role(Role::Row).children(
                columns.iter().enumerate().map(|(i, column)| {
                    cell(i)
                        .id(id(format!("head-{i}")))
                        .role(Role::ColumnHeader)
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(t.text_muted))
                        .child(column.clone())
                }),
            ))
            .when(rows.is_empty(), |d| {
                d.child(
                    line().child(
                        div()
                            .p(px(space(Space::Sm)))
                            .text_color(rgb(t.text))
                            .child(empty.to_owned()),
                    ),
                )
            })
            .children(rows.iter().map(|row| {
                line()
                    .id(id(format!("row-{}", row.key)))
                    .role(Role::Row)
                    .children(row.cells.iter().enumerate().map(|(i, view)| {
                        cell(i)
                            .id(id(format!("row-{}-{i}", row.key)))
                            .role(Role::Cell)
                            .child(inside.view(view, &format!("{path}.{}.{i}", row.key)))
                    }))
            }))
            .into_any_element()
    }

    /// One figure under its label, in a bordered box.
    fn stat(&self, label: &str, value: &str) -> AnyElement {
        let t = self.theme;
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(space(Space::Xs)))
            .p(px(space(Space::Md)))
            .bg(rgb(t.surface))
            .border_1()
            .border_color(rgb(t.border))
            .rounded(px(t.radius))
            .child(
                div()
                    .text_size(px(t.font_sm))
                    .text_color(rgb(t.text_muted))
                    .child(label.to_owned()),
            )
            .child(
                div()
                    .text_size(px(t.font_lg))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(t.text))
                    .child(value.to_owned()),
            )
            .into_any_element()
    }

    /// What an empty list shows: a muted, bordered box with a title and one
    /// sentence, as `.autumn-empty-state` draws it.
    fn empty(&self, title: &str, body: &str) -> AnyElement {
        let t = self.theme;
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(space(Space::Sm)))
            .py(px(space(Space::Xl)))
            .px(px(space(Space::Md)))
            .bg(rgb(t.surface_muted))
            .border_1()
            .border_dashed()
            .border_color(rgb(t.border))
            .rounded(px(t.radius))
            .text_center()
            .child(
                div()
                    .text_size(px(t.font_lg))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text))
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .text_size(px(t.font_md))
                    .text_color(rgb(t.text_muted))
                    .child(body.to_owned()),
            )
            .into_any_element()
    }

    /// A node of web-only markup. The client does not draw HTML; it shows
    /// an error panel in its place, so a screen that needs `Raw` is visible
    /// as one.
    fn raw(&self, bytes: usize, path: &str) -> AnyElement {
        error_panel(
            self.theme,
            &format!("raw-{path}"),
            &raw_message(bytes),
            "This node is drawn only on the web. A native client does not draw HTML.",
        )
    }
}

/// The message a `Raw` node shows.
#[must_use]
pub fn raw_message(bytes: usize) -> String {
    let unit = if bytes == 1 { "byte" } else { "bytes" };
    format!("web-only content: {bytes} {unit} of HTML")
}

/// A red panel with a title and a detail line, for a node the client cannot
/// draw or a screen it could not load.
pub fn error_panel(theme: &Theme, id: &str, title: &str, detail: &str) -> AnyElement {
    div()
        .id(SharedString::from(id.to_owned()))
        .role(Role::Alert)
        .flex()
        .flex_col()
        .gap(px(space(Space::Xs)))
        .p(px(SPACE_3))
        .bg(rgb(theme.danger_light))
        .border_1()
        .border_color(rgb(theme.danger))
        .rounded(px(theme.radius))
        .child(
            div()
                .text_size(px(theme.font_md))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme.danger_hover))
                .child(title.to_owned()),
        )
        .child(
            div()
                .text_size(px(theme.font_sm))
                .text_color(rgb(theme.text))
                .child(detail.to_owned()),
        )
        .into_any_element()
}

/// How far to move `item` so that it and a margin are inside `view`. Each is
/// a top and a bottom. An item that does not fit shows its top.
fn nudge(item: (f32, f32), view: (f32, f32)) -> f32 {
    let (top, bottom) = (item.0 - REVEAL_PX, item.1 + REVEAL_PX);
    if top < view.0 || bottom - top > view.1 - view.0 {
        view.0 - top
    } else if bottom > view.1 {
        view.1 - bottom
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_raw_message_names_the_size() {
        assert_eq!(raw_message(0), "web-only content: 0 bytes of HTML");
        assert_eq!(raw_message(1), "web-only content: 1 byte of HTML");
        assert_eq!(raw_message(812), "web-only content: 812 bytes of HTML");
    }

    #[test]
    fn a_control_scrolls_only_as_far_as_it_must() {
        let view = (100.0, 500.0);
        assert!((nudge((200.0, 240.0), view) - 0.0).abs() < f32::EPSILON);
        assert!((nudge((600.0, 640.0), view) + 196.0).abs() < f32::EPSILON);
        assert!((nudge((20.0, 60.0), view) - 136.0).abs() < f32::EPSILON);
        // Taller than the view: its top shows.
        assert!((nudge((300.0, 900.0), view) + 144.0).abs() < f32::EPSILON);
    }
}
