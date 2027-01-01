//! The controls of a form: an input, a select and a checkbox, with their
//! labels, hints and errors, as `.autumn-field` draws them on the web.
//!
//! GPUI has no select. This one is a button that shows its options below it,
//! in the page, so nothing can cover or cut them.

use autumn_view::{Choice, Key, Space, View};
use gpui::{
    AnyElement, ClickEvent, FontWeight, KeyDownEvent, Role, SharedString, Toggled, div, prelude::*,
    px, rgb,
};

use crate::app::Slot;
use crate::render::Painter;
use crate::theme::{REM_PX, space};

/// The side of a checkbox, 1 rem.
pub const BOX_PX: f32 = REM_PX;

/// What an input that holds nothing asks for.
pub const FILL_IN: &str = "Fill in this field.";

/// What a control that holds nothing asks for.
const fn fill_in(control: &View) -> &'static str {
    match control {
        View::Select { .. } => "Choose an option.",
        _ => FILL_IN,
    }
}

/// What a screen reader says of a control after its name: `note`, its error
/// or its hint, and first whether it is required. GPUI has no attribute for
/// that.
#[must_use]
pub fn description(required: bool, note: Option<&str>) -> Option<String> {
    match (required, note) {
        (true, Some(note)) => Some(format!("Required. {note}")),
        (true, None) => Some("Required.".to_owned()),
        (false, note) => note.map(str::to_owned),
    }
}

impl<'a> Painter<'a, '_> {
    /// The control `node`, one of [`View::Input`], [`View::Select`] and
    /// [`View::Checkbox`].
    pub fn control(&self, node: &'a View, path: &str) -> AnyElement {
        let slot = node.control().and_then(|(name, _)| {
            let form = self.form?;
            self.fields
                .get(&(form.clone(), name.clone()))
                .map(|slot| (form, name, slot))
        });
        let focus = slot.map(|(_, _, slot)| slot.focus_handle(self.cx));
        let control = match (node, slot) {
            (
                View::Input {
                    label,
                    hint,
                    required,
                    error,
                    ..
                },
                Some((form, name, Slot::Text { field, .. })),
            ) => self.field(
                label,
                *required,
                hint.as_deref(),
                self.warning(form, name, node).or(error.as_deref()),
                field.clone().into_any_element(),
                path,
            ),
            (
                View::Select {
                    label,
                    options,
                    value,
                    required,
                    error,
                    ..
                },
                Some((form, name, slot)),
            ) => {
                let error = self.warning(form, name, node).or(error.as_deref());
                let select = self.select(form, name, slot, label, options, value, *required, error);
                self.field(label, *required, None, error, select, path)
            }
            (View::Checkbox { label, checked, .. }, Some((form, name, slot))) => {
                self.checkbox(form, name, slot, label, *checked)
            }
            _ => div().into_any_element(),
        };
        match focus {
            Some(focus) => self.revealed(focus, control),
            None => control,
        }
    }

    /// What to say at the control `name` when it stopped a submit.
    fn warning(&self, form: &Key, name: &Key, node: &View) -> Option<&'static str> {
        self.missing
            .is_some_and(|(f, n)| f == form && n == name)
            .then(|| fill_in(node))
    }

    /// `control` under its label, its error and its hint.
    fn field(
        &self,
        label: &str,
        required: bool,
        hint: Option<&str>,
        error: Option<&str>,
        control: AnyElement,
        path: &str,
    ) -> AnyElement {
        let t = self.theme;
        let error = error.map(|error| {
            div()
                .id(SharedString::from(format!("error-{path}")))
                .role(Role::Alert)
                .text_size(px(t.font_sm))
                .text_color(rgb(t.danger))
                .child(error.to_owned())
        });
        let hint = hint.map(|hint| {
            div()
                .text_size(px(t.font_sm))
                .text_color(rgb(t.text_muted))
                .child(hint.to_owned())
        });
        div()
            .flex()
            .flex_col()
            .gap(px(space(Space::Xs)))
            .child(
                div()
                    .text_size(px(t.font_sm))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(t.text))
                    .flex()
                    .flex_row()
                    .gap(px(space(Space::Xs)))
                    .child(label.to_owned())
                    .when(required, |d| {
                        d.child(div().text_color(rgb(t.danger)).child("*"))
                    }),
            )
            .children(error)
            .children(hint)
            .child(control)
            .into_any_element()
    }

    /// A button that reads the chosen option, and the options below it while
    /// the user chooses. Up and Down change the choice, as in a browser.
    #[allow(clippy::too_many_arguments)] // The parts of one node.
    fn select(
        &self,
        form: &Key,
        name: &Key,
        slot: &Slot,
        label: &str,
        options: &[Choice],
        value: &str,
        required: bool,
        error: Option<&str>,
    ) -> AnyElement {
        let t = self.theme;
        let id = format!("{form}_{name}");
        let open = self.choosing.is_some_and(|(f, n)| f == form && n == name);
        let at = options.iter().position(|option| option.value == value);
        let chosen = at.map_or("", |at| options[at].label.as_str());
        let (edge, ring) = if error.is_some() {
            (t.danger, t.danger_hover)
        } else {
            (t.control_border, t.primary)
        };
        // What Up and Down choose.
        let near = |step: isize| {
            at.and_then(|at| at.checked_add_signed(step))
                .and_then(|at| options.get(at))
                .map(|option| option.value.clone())
        };
        let (up, down) = (near(-1), near(1));
        let (key_form, key_name) = (form.clone(), name.clone());
        let (press_form, press_name) = (form.clone(), name.clone());
        let button = div()
            .id(SharedString::from(format!("select-{id}")))
            .role(Role::ComboBox)
            .aria_label(label.to_owned())
            .aria_value(chosen.to_owned())
            .aria_expanded(open)
            .when_some(
                description(required, error),
                gpui::StatefulInteractiveElement::aria_description,
            )
            .track_focus(&slot.focus_handle(self.cx))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(space(Space::Xl) + space(Space::Sm)))
            .px(px(0.75 * REM_PX))
            .bg(rgb(t.surface))
            .border_1()
            .border_color(rgb(edge))
            .rounded(px(t.radius))
            .focus(move |s| s.border_color(rgb(ring)))
            .text_size(px(t.font_sm))
            .text_color(rgb(t.text))
            .cursor_pointer()
            .on_key_down(
                self.cx
                    .listener(move |client, event: &KeyDownEvent, window, cx| {
                        let value = match event.keystroke.key.as_str() {
                            "up" => &up,
                            "down" => &down,
                            "escape" if open => {
                                client.choose(&key_form, &key_name, cx);
                                return;
                            }
                            _ => return,
                        };
                        cx.stop_propagation();
                        if let Some(value) = value {
                            client.set(&key_form, &key_name, value, window, cx);
                        }
                    }),
            )
            .on_click(self.cx.listener(move |client, _: &ClickEvent, _, cx| {
                client.choose(&press_form, &press_name, cx);
            }))
            .child(div().flex_1().min_w_0().truncate().child(chosen.to_owned()))
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(t.text_muted))
                    .child(if open { "▴" } else { "▾" }),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(space(Space::Xs)))
            .child(button)
            .when(open, |d| {
                d.child(self.options(form, name, label, options, value))
            })
            .into_any_element()
    }

    /// The options of a select. A press chooses one.
    fn options(
        &self,
        form: &Key,
        name: &Key,
        label: &str,
        options: &[Choice],
        value: &str,
    ) -> AnyElement {
        let t = self.theme;
        let count = options.len();
        div()
            .id(SharedString::from(format!("options-{form}_{name}")))
            .role(Role::ListBox)
            .aria_label(label.to_owned())
            .flex()
            .flex_col()
            .p(px(space(Space::Xs)))
            .bg(rgb(t.surface))
            .border_1()
            .border_color(rgb(t.border))
            .rounded(px(t.radius))
            .text_size(px(t.font_sm))
            .text_color(rgb(t.text))
            .children(options.iter().enumerate().map(|(i, option)| {
                let selected = option.value == value;
                let (form, name, value) = (form.clone(), name.clone(), option.value.clone());
                let ring = t.primary;
                div()
                    .id(SharedString::from(format!("option-{form}_{name}-{i}")))
                    .role(Role::ListBoxOption)
                    .aria_label(option.label.clone())
                    .aria_selected(selected)
                    .aria_position_in_set(i + 1)
                    .aria_size_of_set(count)
                    .focusable()
                    .tab_stop(true)
                    .px(px(space(Space::Sm)))
                    .py(px(space(Space::Xs)))
                    .rounded(px(t.radius))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(t.surface_muted)))
                    .focus_visible(move |s| s.border_color(rgb(ring)))
                    .on_click(self.cx.listener(move |client, _: &ClickEvent, window, cx| {
                        client.set(&form, &name, &value, window, cx);
                    }))
                    .child(option.label.clone())
            }))
            .into_any_element()
    }

    /// The box of a checkbox, and the sign in it.
    pub(crate) fn mark(&self, state: Toggled) -> AnyElement {
        let t = self.theme;
        let sign = match state {
            Toggled::True => Some("✓"),
            Toggled::Mixed => Some("−"),
            Toggled::False => None,
        };
        let on = sign.is_some();
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(BOX_PX))
            .rounded(px(t.radius / 2.0))
            .border_1()
            .border_color(rgb(if on { t.primary } else { t.control_border }))
            .bg(rgb(if on { t.primary } else { t.surface }))
            .text_color(rgb(t.on_primary))
            .text_size(px(BOX_PX * 0.75))
            .line_height(px(BOX_PX))
            .children(sign)
            .into_any_element()
    }

    /// A box and its label on one line. A press on either one changes it.
    fn checkbox(
        &self,
        form: &Key,
        name: &Key,
        slot: &Slot,
        label: &str,
        checked: bool,
    ) -> AnyElement {
        let t = self.theme;
        let ring = t.primary;
        let next = if checked { "false" } else { "true" };
        let (press_form, press_name) = (form.clone(), name.clone());
        let state = if checked {
            Toggled::True
        } else {
            Toggled::False
        };
        div()
            .flex()
            .child(
                div()
                    .id(SharedString::from(format!("checkbox-{form}_{name}")))
                    .role(Role::CheckBox)
                    .aria_label(label.to_owned())
                    .aria_toggled(state)
                    .track_focus(&slot.focus_handle(self.cx))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(space(Space::Sm)))
                    .px(px(space(Space::Xs)))
                    .rounded(px(t.radius))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible(move |s| s.border_color(rgb(ring)))
                    .text_size(px(t.font_sm))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(t.text))
                    .cursor_pointer()
                    .on_click(self.cx.listener(move |client, _: &ClickEvent, window, cx| {
                        client.set(&press_form, &press_name, next, window, cx);
                    }))
                    .child(self.mark(state))
                    .child(label.to_owned()),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_required_control_says_so_before_its_note() {
        assert_eq!(description(false, None), None);
        assert_eq!(description(false, Some("Bad.")).as_deref(), Some("Bad."));
        assert_eq!(description(true, None).as_deref(), Some("Required."));
        assert_eq!(
            description(true, Some(FILL_IN)).as_deref(),
            Some("Required. Fill in this field.")
        );
    }
}
