//! A table: its headers, its rows, and the checkboxes of the rows a user
//! picks.

use autumn_view::{Column, Key, Order, Picks, Sort, Space, TableRow, all_picked};
use gpui::{
    AnyElement, ClickEvent, FontWeight, Role, SharedString, Toggled, div, prelude::*, px, relative,
    rgb,
};

use crate::columns;
use crate::controls::BOX_PX;
use crate::render::Painter;
use crate::theme::space;

/// What the checkbox that picks every row shows.
#[must_use]
pub fn picked_state(rows: &[TableRow]) -> Toggled {
    let any = rows
        .iter()
        .any(|row| row.pick.as_ref().is_some_and(|pick| pick.picked));
    if all_picked(rows) {
        Toggled::True
    } else if any {
        Toggled::Mixed
    } else {
        Toggled::False
    }
}

/// The sign of the order the rows have now, and what a screen reader says of
/// the header. GPUI has no attribute for an order.
#[must_use]
pub fn sorted(label: &str, order: Option<Order>) -> (&'static str, String) {
    match order {
        None => ("", format!("{label}, sort")),
        Some(Order::Ascending) => (" ▲", format!("{label}, sorted ascending")),
        Some(Order::Descending) => (" ▼", format!("{label}, sorted descending")),
    }
}

impl<'a> Painter<'a, '_> {
    /// A table: muted headers, a rule below each row, and columns sized by
    /// [`columns::shares`]. The checkboxes have a narrow column of their own.
    pub fn table(
        &self,
        key: &Key,
        columns: &[Column],
        picks: Option<&Picks>,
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
        // What is beside the checkboxes, so the shares are of the rest.
        let rest = || div().flex().flex_row().flex_1().min_w_0();
        let pad = px(space(Space::Sm));
        // As high as a line of text, so the box is level with the cells.
        let pick_cell = || {
            div()
                .flex()
                .flex_none()
                .items_center()
                .w(px(BOX_PX) + pad * 2.0)
                .h(px(t.font_md * 1.5) + pad * 2.0)
                .p(pad)
        };
        let shares = columns::shares(columns, rows);
        let inside = self.in_a_cell();
        let cell = |i: usize| div().w(relative(shares[i])).min_w_0().p(pad);
        let id = |part: String| SharedString::from(format!("table-{key}-{part}"));
        let head = line()
            .id(id("head".to_owned()))
            .role(Role::Row)
            .when_some(picks, |d, picks| {
                let state = picked_state(rows);
                let all = self.pick(picks, None, &picks.all, state);
                d.child(
                    pick_cell()
                        .id(id("head-pick".to_owned()))
                        .role(Role::ColumnHeader)
                        .child(all),
                )
            })
            .child(
                rest().children(columns.iter().enumerate().map(|(i, column)| {
                    cell(i)
                        .id(id(format!("head-{i}")))
                        .role(Role::ColumnHeader)
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(t.text_muted))
                        .child(self.header(column, &format!("{path}.h{i}")))
                })),
            );
        div()
            .id(SharedString::from(format!("table-{key}")))
            .role(Role::Table)
            .flex()
            .flex_col()
            .w_full()
            .child(head)
            .when(rows.is_empty(), |d| {
                d.child(line().child(div().p(pad).text_color(rgb(t.text)).child(empty.to_owned())))
            })
            .children(rows.iter().map(|row| {
                line()
                    .id(id(format!("row-{}", row.key)))
                    .role(Role::Row)
                    .when_some(picks, |d, picks| {
                        let pick = row.pick.as_ref().map(|pick| {
                            let state = if pick.picked {
                                Toggled::True
                            } else {
                                Toggled::False
                            };
                            self.pick(picks, Some(&row.key), &pick.label, state)
                        });
                        d.child(
                            pick_cell()
                                .id(id(format!("row-{}-pick", row.key)))
                                .role(Role::Cell)
                                .children(pick),
                        )
                    })
                    .child(
                        rest().children(row.cells.iter().enumerate().map(|(i, view)| {
                            cell(i)
                                .id(id(format!("row-{}-{i}", row.key)))
                                .role(Role::Cell)
                                .child(inside.view(view, &format!("{path}.{}.{i}", row.key)))
                        })),
                    )
            }))
            .into_any_element()
    }

    /// A column header. One that sorts is a link, with the order the rows have
    /// now.
    fn header(&self, column: &Column, path: &str) -> AnyElement {
        let Some(Sort { href, order }) = &column.sort else {
            return column.label.clone().into_any_element();
        };
        let (sign, name) = sorted(&column.label, *order);
        let href = href.clone();
        let fg = self.theme.text;
        div()
            .id(SharedString::from(format!("sort-{path}")))
            .role(Role::Link)
            .aria_label(name)
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .hover(gpui::Styled::underline)
            .focus_visible(move |s| s.text_color(rgb(fg)).underline())
            .on_click(self.cx.listener(move |client, _: &ClickEvent, _, cx| {
                client.navigate(href.clone(), cx);
            }))
            .child(format!("{}{sign}", column.label))
            .into_any_element()
    }

    /// The checkbox that picks `row`, or every row when there is none.
    fn pick(&self, picks: &Picks, row: Option<&Key>, label: &str, state: Toggled) -> AnyElement {
        let Some(form) = self.form.cloned() else {
            return div().into_any_element();
        };
        let ring = self.theme.text;
        // A key has no `_`, so a row named `all` is not the checkbox for all.
        let part = row.map_or_else(|| "_all".to_owned(), ToString::to_string);
        let (name, row) = (picks.name.clone(), row.cloned());
        let picked = state != Toggled::True;
        div()
            .id(SharedString::from(format!("pick-{form}_{name}_{part}")))
            .role(Role::CheckBox)
            .aria_label(label.to_owned())
            .aria_toggled(state)
            .focusable()
            .tab_stop(true)
            .flex_none()
            .rounded(px(self.theme.radius / 2.0))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(move |s| s.border_color(rgb(ring)))
            .cursor_pointer()
            .on_click(self.cx.listener(move |client, _: &ClickEvent, _, cx| {
                client.pick(&form, &name, row.as_ref(), picked, cx);
            }))
            .child(self.mark(state))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use autumn_view::{table_row, text};

    use super::*;

    #[test]
    fn the_checkbox_for_all_follows_the_rows() {
        let row = |key: &str| table_row(Key::new(key).expect("key"), [text("x")]);
        let of = |picked: &[bool]| {
            let mut rows = vec![row("none")];
            for (i, picked) in picked.iter().enumerate() {
                let mut one = row(&i.to_string()).pick("Select x");
                one.pick.as_mut().expect("a pick").picked = *picked;
                rows.push(one);
            }
            picked_state(&rows)
        };
        assert_eq!(of(&[]), Toggled::False);
        assert_eq!(of(&[false, false]), Toggled::False);
        assert_eq!(of(&[true, false]), Toggled::Mixed);
        assert_eq!(of(&[true, true]), Toggled::True);
    }

    #[test]
    fn a_sorted_header_says_so() {
        assert_eq!(sorted("Name", None), ("", "Name, sort".to_owned()));
        let (sign, name) = sorted("Name", Some(Order::Descending));
        assert_eq!((sign, name.as_str()), (" ▼", "Name, sorted descending"));
    }
}
