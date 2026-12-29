//! The hosts that read ordinary markup inside them: a table and details.
//!
//! A table has columns, rows and cells, and HTML has a tag for each. So the
//! host is marked, and its parts are the tags a model writes anyway:
//!
//! ```html
//! <table data-view="table" data-view-key="jobs" data-view-empty="No jobs.">
//!   <thead><tr><th>Name</th></tr></thead>
//!   <tbody><tr data-view-key="mail"><td>send_mail</td></tr></tbody>
//! </table>
//! ```
//!
//! The same document then draws a table through `Document::render` too. A
//! part takes no attribute but `class` and `data-view-*`, as every lowered
//! element.

use std::collections::BTreeSet;

use crate::{Action, Key, Space, TableRow, View, details, is_blank, stack, table, table_row};
use autumn_constela::Element;
use autumn_constela::tree::Node;

use super::error::{LowerError, TreePath};
use super::host::MARKER;
use super::walk::{
    Walker, flatten_islands, ignorable, key_fault, one_or_stack, plain, prop_fault, required,
    text_only, tone,
};
use super::web_only;

/// A part of a host and where it is.
type Part<'n> = (&'n Element, TreePath);

impl<A: Action> Walker<'_, '_, A> {
    /// A table host: one `thead`, then rows, each in the table or in a
    /// `tbody`.
    pub(super) fn table(
        &self,
        element: &Element,
        path: &TreePath,
        depth: usize,
    ) -> Result<View, LowerError> {
        let key = self.prefixed_key(element, path)?;
        let empty = required(element, "empty", path)?;
        let mut parts = parts(
            element,
            path,
            &["thead", "tbody", "tr"],
            "a table host holds one <thead>, then <tr> or <tbody>",
        )?
        .into_iter();
        let needs_head = |at: &TreePath| prop_fault(at, "a table host starts with a <thead>");
        let columns = match parts.next() {
            Some((head, at)) if head.tag() == "thead" => columns(head, &at)?,
            Some((_, at)) => return Err(needs_head(&at)),
            None => return Err(needs_head(path)),
        };

        let mut seen = BTreeSet::new();
        let mut rows = Vec::new();
        for (part, at) in parts {
            match part.tag() {
                "thead" => return Err(prop_fault(&at, "a table host holds one <thead>")),
                "tbody" => {
                    for (row, at) in self::parts(part, &at, &["tr"], "a <tbody> holds only <tr>")? {
                        rows.push(self.table_row(row, &at, columns.len(), &mut seen, depth)?);
                    }
                }
                _ => rows.push(self.table_row(part, &at, columns.len(), &mut seen, depth)?),
            }
        }
        Ok(table(key, columns, rows, empty))
    }

    /// One row, with a cell for each column.
    fn table_row(
        &self,
        row: &Element,
        path: &TreePath,
        columns: usize,
        seen: &mut BTreeSet<Key>,
        depth: usize,
    ) -> Result<TableRow, LowerError> {
        let own = required(row, "key", path)?;
        let key = Key::new(own).map_err(|err| key_fault(path, own, &err.to_string()))?;
        if !seen.insert(key.clone()) {
            return Err(key_fault(
                path,
                own,
                "the table already has a row with this key",
            ));
        }
        let cells = parts(
            row,
            path,
            &["td"],
            "a row holds only <td>, with a header only in the <thead>",
        )?;
        if cells.len() != columns {
            return Err(prop_fault(
                path,
                &format!(
                    "this row has {}, and the table has {}",
                    count(cells.len(), "cell"),
                    count(columns, "column")
                ),
            ));
        }
        let cells: Result<Vec<View>, LowerError> = cells
            .into_iter()
            .map(|(cell, at)| self.cell(cell, &at, depth))
            .collect();
        Ok(table_row(key, cells?))
    }

    /// One cell. Pieces of text are one text, as in a paragraph. A blank cell
    /// stays, so the cells after it keep their columns.
    fn cell(&self, cell: &Element, path: &TreePath, depth: usize) -> Result<View, LowerError> {
        if let Some(text) = text_only(cell) {
            let tone = tone(cell, path)?;
            let text = if is_blank(&text) { String::new() } else { text };
            return Ok(View::Text { text, tone });
        }
        let views = self.children(cell, path, depth.saturating_add(1))?;
        Ok(one_or_stack(views).unwrap_or_else(|| crate::text("")))
    }

    /// A details host: a `summary`, then what it opens.
    pub(super) fn details(
        &self,
        element: &Element,
        path: &TreePath,
        depth: usize,
    ) -> Result<View, LowerError> {
        const NEEDS: &str = "a details host starts with a <summary> that holds only text";
        let key = self.prefixed_key(element, path)?;
        let mut nodes = Vec::new();
        flatten_islands(element.children(), path, &mut nodes);
        let mut nodes = nodes.into_iter().filter(|(node, _)| !blank(node));
        let summary = match nodes.next() {
            Some((node @ Node::Element(summary), at)) if summary.tag() == "summary" => {
                in_place(node, summary, &at)?;
                text_only(summary)
                    .filter(|text| !is_blank(text))
                    .ok_or_else(|| prop_fault(&at, NEEDS))?
            }
            Some((_, at)) => return Err(prop_fault(&at, NEEDS)),
            None => return Err(prop_fault(path, NEEDS)),
        };
        let mut body = Vec::new();
        for (node, at) in nodes {
            self.lower_into(node, &at, depth.saturating_add(1), &mut body)?;
        }
        let body = one_or_stack(body).unwrap_or_else(|| stack(Space::Md, []));
        Ok(details(key, summary, body))
    }
}

/// The names of the columns, from a `thead`.
fn columns(head: &Element, path: &TreePath) -> Result<Vec<String>, LowerError> {
    const ONE_ROW: &str = "a <thead> holds one <tr>";
    let mut rows = parts(head, path, &["tr"], ONE_ROW)?.into_iter();
    let (Some((row, at)), None) = (rows.next(), rows.next()) else {
        return Err(prop_fault(path, ONE_ROW));
    };
    let headers = parts(row, &at, &["th"], "a row of a <thead> holds only <th>")?;
    if headers.is_empty() {
        return Err(prop_fault(&at, "a table needs at least one <th>"));
    }
    headers
        .into_iter()
        .map(|(header, at)| {
            text_only(header)
                .filter(|text| !is_blank(text))
                .ok_or_else(|| {
                    prop_fault(
                        &at,
                        "a column needs a name: a <th> holds only text, and not blank text",
                    )
                })
        })
        .collect()
}

/// The children of `element`, each an element with one of `tags`, with
/// islands opened in place and blank text dropped. `rule` says what belongs
/// here.
fn parts<'n>(
    element: &'n Element,
    path: &TreePath,
    tags: &[&str],
    rule: &str,
) -> Result<Vec<Part<'n>>, LowerError> {
    let mut nodes = Vec::new();
    flatten_islands(element.children(), path, &mut nodes);
    nodes
        .into_iter()
        .filter(|(node, _)| !blank(node))
        .map(|(node, at)| match node {
            Node::Element(part) if tags.contains(&part.tag()) => {
                in_place(node, part, &at)?;
                Ok((&**part, at))
            }
            _ => Err(prop_fault(
                &at,
                &format!("{rule}, not {}", web_only::describe(node)),
            )),
        })
        .collect()
}

/// Refuse a part that carries what its view cannot: a host marker, a binding,
/// a ref, or an attribute with a meaning.
fn in_place(node: &Node, part: &Element, path: &TreePath) -> Result<(), LowerError> {
    let tag = part.tag();
    if part.attribute(MARKER).is_some() {
        return Err(prop_fault(
            path,
            &format!("a <{tag}> here is a part of its host; put the host inside it"),
        ));
    }
    if let Some(fault) = web_only::own_fault(node, path) {
        return Err(fault);
    }
    // A `scope` on a header says what its place in the table already does.
    let extra: &[&str] = if tag == "th" { &["scope"] } else { &[] };
    if plain(part, extra) {
        return Ok(());
    }
    let what = part
        .attributes()
        .map(autumn_constela::Attribute::name)
        .find(|name| !ignorable(name) && !extra.contains(name))
        .map_or_else(
            || "a ref".to_owned(),
            |name| format!("the attribute {name:?}"),
        );
    Err(prop_fault(
        path,
        &format!("this <{tag}> has {what}, which no view holds; use only class and data-view-*"),
    ))
}

fn blank(node: &Node) -> bool {
    matches!(node, Node::Text(text) if is_blank(text))
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}
