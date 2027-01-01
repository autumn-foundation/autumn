//! How wide each column of a table is drawn.
//!
//! GPUI lays out boxes, not tables, so a column does not know what its cells
//! hold. These weights stand in for a browser's table layout.

use autumn_view::{TableRow, View};

/// The least a column weighs, in characters.
const MIN: usize = 5;
/// The most, so one long cell wraps and leaves room for the rest.
const MAX: usize = 32;
/// What a cell's own padding is worth.
const PADDING: usize = 5;
/// What a button's padding is worth.
const BUTTON: usize = 5;

/// The share of the table's width each column takes. The shares add up to 1.
#[must_use]
pub fn shares(columns: &[String], rows: &[TableRow]) -> Vec<f32> {
    let weights: Vec<u16> = columns
        .iter()
        .enumerate()
        .map(|(i, header)| {
            let cells = rows.iter().filter_map(|row| row.cells.get(i)).map(width);
            let widest = cells.max().unwrap_or(0).max(header.chars().count());
            // The bounds keep it far below `u16::MAX`.
            u16::try_from(widest.clamp(MIN, MAX) + PADDING).unwrap_or(u16::MAX)
        })
        .collect();
    let total: f32 = weights.iter().map(|weight| f32::from(*weight)).sum();
    weights
        .iter()
        .map(|weight| f32::from(*weight) / total)
        .collect()
}

/// About how many characters wide `view` is with no line break.
fn width(view: &View) -> usize {
    match view {
        View::Text { text, .. } | View::Heading { text, .. } => text.chars().count(),
        View::Link {
            label,
            variant: None,
            ..
        }
        | View::Details { summary: label, .. } => label.chars().count(),
        View::Link { label, .. } | View::Button { label, .. } | View::Submit { label, .. } => {
            label.chars().count() + BUTTON
        }
        View::Row { children, .. } => children.iter().map(width).sum(),
        other => other.children().into_iter().map(width).max().unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use autumn_view::{Key, Space, muted, stack, table_row, text};

    use super::*;

    #[test]
    fn a_column_is_as_wide_as_what_it_holds_within_bounds() {
        let names = ["Job".to_owned(), "At".to_owned(), "Error".to_owned()];
        let row = table_row(
            Key::new("1").expect("key"),
            [
                stack(Space::Xs, [text("sweep"), muted("queue default")]),
                muted("-"),
                text("x".repeat(500)),
            ],
        );
        let shares = shares(&names, &[row]);
        let total: f32 = shares.iter().sum();
        assert!((total - 1.0).abs() < 1e-5, "{shares:?}");
        assert!(shares[1] < shares[0] && shares[0] < shares[2], "{shares:?}");
        assert!(shares[2] < 0.7, "a long cell takes it all: {shares:?}");
    }

    #[test]
    fn an_empty_table_shares_by_its_headers() {
        let names = ["Last Run Status".to_owned(), "Name".to_owned()];
        let shares = shares(&names, &[]);
        assert!(shares[0] > shares[1], "{shares:?}");
    }
}
