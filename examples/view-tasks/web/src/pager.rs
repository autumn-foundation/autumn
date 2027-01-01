//! Links to the pages of a list.

use std::collections::BTreeSet;

use autumn_view::{View, link, muted, strong};

/// The page before, the numbered pages, and the page after. `to` gives the
/// path of a page.
pub fn links(
    page: u64,
    total: u64,
    (before, after): (&str, &str),
    to: impl Fn(u64) -> String,
) -> Vec<View> {
    let mut parts = Vec::new();
    if page > 1 {
        parts.push(link(before, to(page - 1)));
    }
    let mut previous = 0;
    for number in shown(page, total) {
        if number > previous + 1 {
            parts.push(muted("…"));
        }
        parts.push(if number == page {
            strong(number.to_string())
        } else {
            link(number.to_string(), to(number))
        });
        previous = number;
    }
    if page < total {
        parts.push(link(after, to(page + 1)));
    }
    parts
}

/// The pages a pager names: the first, the last, and those next to `page`.
pub fn shown(page: u64, total: u64) -> BTreeSet<u64> {
    let near = page.saturating_sub(1)..=page.saturating_add(1);
    near.chain([1, total])
        .filter(|number| (1..=total).contains(number))
        .collect()
}
