//! A question over the screen that the user answers before anything else.

use autumn_view::{ActionRef, Space};
use gpui::{
    ClickEvent, Context, FocusHandle, FontWeight, IntoElement, KeyDownEvent, Role, Window, div,
    prelude::*, px, rgb, rgba,
};

use crate::app::Client;
use crate::theme::{REM_PX, Theme, space};

/// The widest the question grows, 28 rem.
const WIDTH_PX: f32 = 28.0 * REM_PX;
/// What dims the screen behind it.
const SHADE: u32 = 0x0000_0080;

/// A question, and what a yes runs.
pub struct Ask {
    question: String,
    /// What a yes runs.
    pub rest: ActionRef,
    yes: FocusHandle,
    no: FocusHandle,
    /// If the question took the focus.
    focused: bool,
    /// What had the focus before.
    back: Option<FocusHandle>,
}

impl Ask {
    /// Ask `question` before `rest` runs.
    pub fn new(question: String, rest: ActionRef, cx: &Context<Client>) -> Self {
        Self {
            question,
            rest,
            yes: cx.focus_handle().tab_stop(true),
            no: cx.focus_handle().tab_stop(true),
            focused: false,
            back: None,
        }
    }

    /// Take the focus, once. It goes to "Cancel", so a second Enter does not
    /// run what the first one asked for.
    pub fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Client>) {
        if !self.focused {
            self.focused = true;
            self.back = window.focused(cx);
            window.focus(&self.no, cx);
        }
    }

    /// Move the focus to the other button. It does not leave the question.
    pub fn next(&self, window: &mut Window, cx: &mut Context<Client>) {
        let other = if self.no.is_focused(window) {
            &self.yes
        } else {
            &self.no
        };
        window.focus(other, cx);
    }

    /// Give the focus back to what had it.
    pub fn give_back(&self, window: &mut Window, cx: &mut Context<Client>) {
        if let Some(back) = &self.back {
            window.focus(back, cx);
        }
    }

    /// The question over a dimmed screen that takes no press.
    pub fn view(&self, t: &Theme, cx: &Context<Client>) -> impl IntoElement {
        let button = |yes: bool, label: &'static str, focus: &FocusHandle| {
            let (bg, fg, edge, hover) = if yes {
                (t.primary, t.on_primary, t.primary, t.primary_hover)
            } else {
                (t.surface, t.text, t.control_border, t.surface_muted)
            };
            let ring = t.text;
            div()
                .id(label)
                .role(Role::Button)
                .aria_label(label)
                .track_focus(focus)
                .flex()
                .items_center()
                .h(px(space(Space::Xl) + space(Space::Sm)))
                .px(px(space(Space::Md)))
                .bg(rgb(bg))
                .text_color(rgb(fg))
                .border_1()
                .border_color(rgb(edge))
                .rounded(px(t.radius))
                .text_size(px(t.font_sm))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(hover)))
                .focus(move |s| s.border_color(rgb(ring)))
                .on_click(cx.listener(move |client, _: &ClickEvent, window, cx| {
                    client.answer(yes, window, cx);
                }))
                .child(label)
        };
        div()
            .id("ask")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p(px(space(Space::Xl)))
            .bg(rgba(SHADE))
            .on_key_down(cx.listener(|client, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    client.answer(false, window, cx);
                }
            }))
            .child(
                div()
                    .id("ask-box")
                    .role(Role::AlertDialog)
                    .aria_label(self.question.clone())
                    .flex()
                    .flex_col()
                    .gap(px(space(Space::Lg)))
                    .w_full()
                    .max_w(px(WIDTH_PX))
                    .p(px(space(Space::Lg)))
                    .bg(rgb(t.surface))
                    .border_1()
                    .border_color(rgb(t.border))
                    .rounded(px(t.radius))
                    .shadow_lg()
                    .text_size(px(t.font_md))
                    .text_color(rgb(t.text))
                    .child(self.question.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(space(Space::Sm)))
                            .child(button(false, "Cancel", &self.no))
                            .child(button(true, "OK", &self.yes)),
                    ),
            )
    }
}
