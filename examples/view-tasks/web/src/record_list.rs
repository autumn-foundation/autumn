//! The admin panel's list of records, ported to a `View`.
//!
//! The original is `model_list_page` in autumn-admin-plugin, written in maud.
//! This one reads the same [`AdminField`]s, [`AdminAction`]s and
//! [`ListResult`], so it shows what ADR 0060 needs to know: how much of a real
//! list a `View` can say. [`RecordList::page`] is the port, and
//! [`ListAction::answer`] is what its forms run.

use autumn_admin_plugin::{AdminAction, AdminField, AdminFieldKind, ListResult, SortDirection};
use autumn_view::{
    ActionError, ActionOutcome, ActionRef, Choice, Column, Effect, Key, KeyError, MAX_INPUT_LEN,
    Order, Space, TableRow, Variant, View, card, choice, form, input, link, link_button, muted,
    pick_table, picks, region, row, select, stack, submit, table_row, text, warning,
};
use serde_json::Value;

use crate::pager;

/// What a list shows of a value nobody may read.
const MASK: &str = "••••••••";
/// The most of a text a cell shows.
const CELL_CHARS: usize = 80;
/// The most of a query value the list reads. Each character is at most two
/// units of [`MAX_INPUT_LEN`], so the search box can always show it again.
const QUERY_CHARS: usize = MAX_INPUT_LEN / 2;
/// The start of the name of a filter in a URL.
const FILTER: &str = "filter.";

/// Which records to show, as the URL says it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListQuery {
    /// The page, from 1.
    pub page: u64,
    /// What to search for.
    pub search: String,
    /// The column to sort by.
    pub sort: Option<String>,
    /// The direction to sort in.
    pub dir: SortDirection,
    /// The filters, sorted by column.
    pub filters: Vec<(String, String)>,
}

impl ListQuery {
    /// Read a query. As in the original, a sort or a filter that `fields` does
    /// not offer is dropped, so a crafted URL cannot name a hidden column.
    pub fn read<'a>(
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
        fields: &[AdminField],
    ) -> Self {
        let mut query = Self {
            page: 1,
            ..Self::default()
        };
        for (name, value) in pairs {
            let value: String = value.chars().take(QUERY_CHARS).collect();
            match name {
                "page" => query.page = value.parse().unwrap_or(1).max(1),
                "q" => query.search = value,
                "sort" => {
                    query.sort = listed(fields)
                        .any(|field| field.sortable && field.name == value)
                        .then_some(value);
                }
                "dir" if value == SortDirection::Desc.as_str() => query.dir = SortDirection::Desc,
                _ => {
                    let column = name.strip_prefix(FILTER).unwrap_or_default();
                    let offered = fields
                        .iter()
                        .any(|field| field.filterable && field.name == column);
                    if offered && !value.is_empty() {
                        query.filters.retain(|(name, _)| name != column);
                        query.filters.push((column.to_owned(), value));
                    }
                }
            }
        }
        query.filters.sort();
        query
    }

    /// What the URL names, without the page.
    fn pairs(&self) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        if !self.search.is_empty() {
            pairs.push(("q".to_owned(), self.search.clone()));
        }
        pairs.extend(self.order());
        pairs
    }

    /// The sort and the filters, which a new search keeps.
    fn order(&self) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        if let Some(sort) = &self.sort {
            pairs.push(("sort".to_owned(), sort.clone()));
            pairs.push(("dir".to_owned(), self.dir.as_str().to_owned()));
        }
        pairs.extend(
            self.filters
                .iter()
                .map(|(name, value)| (format!("{FILTER}{name}"), value.clone())),
        );
        pairs
    }

    /// The path of this query on the list at `path`.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        let mut pairs = self.pairs();
        if self.page > 1 {
            pairs.push(("page".to_owned(), self.page.to_string()));
        }
        if pairs.is_empty() {
            return path.to_owned();
        }
        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        format!("{path}?{query}")
    }

    /// The path that sorts by `column`: the other direction when the list is
    /// sorted by it now.
    fn sorted_by(&self, column: &str, path: &str) -> (String, Option<Order>) {
        let now = (self.sort.as_deref() == Some(column)).then_some(self.dir);
        let next = Self {
            page: 1,
            sort: Some(column.to_owned()),
            dir: now.map_or(SortDirection::Asc, SortDirection::flipped),
            ..self.clone()
        };
        let order = now.map(|dir| match dir {
            SortDirection::Asc => Order::Ascending,
            SortDirection::Desc => Order::Descending,
        });
        (next.url(path), order)
    }
}

/// The columns the list shows. A password never is one.
fn listed(fields: &[AdminField]) -> impl Iterator<Item = &AdminField> {
    fields.iter().filter(|field| {
        field.list_display
            && !matches!(
                field.kind,
                AdminFieldKind::Password | AdminFieldKind::Hidden
            )
    })
}

/// A page of records, and what a user can do with them.
pub struct RecordList<'a> {
    /// What one record is called.
    pub name: &'a str,
    /// What many are called.
    pub plural: &'a str,
    /// Where the list is served.
    pub path: &'a str,
    /// The fields of a record.
    pub fields: &'a [AdminField],
    /// What a user can do with the records they pick.
    pub actions: &'a [AdminAction],
    /// The records on this page.
    pub result: &'a ListResult,
    /// What they answer.
    pub query: &'a ListQuery,
}

impl RecordList<'_> {
    /// The list.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when a name or an id cannot be a key.
    pub fn page(&self) -> Result<View, KeyError> {
        let mut parts = vec![
            self.search()?,
            self.bulk()?,
            region(note_key()?, stack(Space::Xs, [])),
        ];
        if self.result.total_pages() > 1 {
            parts.push(self.pager());
        }
        let add = link_button(
            format!("+ Add {}", self.name.to_lowercase()),
            format!("{}/new", self.path),
            Variant::Primary,
        );
        Ok(stack(
            Space::Lg,
            [
                row(
                    Space::Sm,
                    [link("Admin", "/"), muted("›"), text(self.plural)],
                ),
                row(Space::Sm, [add]),
                card()
                    .title(format!("{} ({})", self.plural, self.result.total))
                    .child(stack(Space::Md, parts))
                    .into(),
            ],
        ))
    }

    /// The search box. It keeps the sort and the filters.
    fn search(&self) -> Result<View, KeyError> {
        let mut find = ActionRef::new("list.find")?;
        for (name, value) in self.query.order() {
            find = find.with(name, value)?;
        }
        Ok(form(
            Key::new("search")?,
            find,
            row(
                Space::Sm,
                [
                    input(Key::new("q")?, "Search")
                        .value(&self.query.search)
                        .into(),
                    submit("Search").variant(Variant::Secondary).into(),
                ],
            ),
        ))
    }

    /// The records, and what to do with the picked ones.
    fn bulk(&self) -> Result<View, KeyError> {
        let mut parts = vec![self.table()?];
        let options: Vec<Choice> = self
            .actions
            .iter()
            .map(|action| choice(action.name, &action.label))
            .collect();
        if !options.is_empty() {
            parts.push(row(
                Space::Sm,
                [
                    select(Key::new("action")?, "With selected", options).into(),
                    submit("Apply").variant(Variant::Secondary).into(),
                ],
            ));
            return Ok(form(
                Key::new("bulk")?,
                ActionRef::new("list.bulk")?,
                stack(Space::Md, parts),
            ));
        }
        Ok(stack(Space::Md, parts))
    }

    fn table(&self) -> Result<View, KeyError> {
        let columns = listed(self.fields)
            .map(|field| {
                let column = Column::new(&field.label);
                if field.sortable {
                    let (href, order) = self.query.sorted_by(field.name, self.path);
                    column.sort(href, order)
                } else {
                    column
                }
            })
            .chain([Column::new("Actions")]);
        let rows: Result<Vec<TableRow>, KeyError> = self
            .result
            .records
            .iter()
            .enumerate()
            .map(|(position, record)| self.record(position, record))
            .collect();
        let (key, empty) = (Key::new("records")?, "No records found.");
        Ok(if self.actions.is_empty() {
            autumn_view::table(key, columns, rows?, empty)
        } else {
            let all = picks(Key::new("ids")?, "Select all rows");
            pick_table(key, all, columns, rows?, empty)
        })
    }

    /// One record. One with no id has no form to open and is not picked.
    fn record(&self, position: usize, record: &Value) -> Result<TableRow, KeyError> {
        let id = record["id"].as_i64().filter(|id| *id >= 0);
        let mut cells: Vec<View> = listed(self.fields)
            .map(|field| cell(record, field))
            .collect();
        let Some(id) = id else {
            cells.push(muted("no id"));
            return Ok(table_row(Key::new(format!("none-{position}"))?, cells));
        };
        cells.push(link("Edit", format!("{}/{id}/edit", self.path)));
        let line = table_row(Key::new(id.to_string())?, cells);
        Ok(if self.actions.is_empty() {
            line
        } else {
            line.pick(format!("Select {} #{id}", self.name.to_lowercase()))
        })
    }

    /// Which records show, and the links to the other pages.
    fn pager(&self) -> View {
        let (page, size, total) = (self.query.page, self.result.per_page, self.result.total);
        let first = size.saturating_mul(page - 1).saturating_add(1).min(total);
        let last = first.saturating_add(size - 1).min(total);
        let mut parts = vec![muted(format!("Showing {first}–{last} of {total}"))];
        let pages = self.result.total_pages();
        parts.extend(pager::links(page, pages, ("← Prev", "Next →"), |page| {
            let query = ListQuery {
                page,
                ..self.query.clone()
            };
            query.url(self.path)
        }));
        row(Space::Md, parts)
    }
}

/// Where the list says why it did not run an action.
fn note_key() -> Result<Key, KeyError> {
    Key::new("list-note")
}

/// What a cell shows of `field`.
fn cell(record: &Value, field: &AdminField) -> View {
    let sealed = field.encrypted && !field.encrypted_visible;
    if sealed || autumn_web::confidential::is_confidential_column_name(field.name) {
        return text(MASK);
    }
    match &record[field.name] {
        Value::Null => muted("—"),
        Value::Bool(true) => text("✓"),
        Value::Bool(false) => muted("✗"),
        Value::String(value) if value.chars().count() > CELL_CHARS => {
            let start: String = value.chars().take(CELL_CHARS).collect();
            text(format!("{start}…"))
        }
        Value::String(value) => text(value),
        other => text(other.to_string()),
    }
}

/// What a form of the list asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListAction {
    /// Show the records of a search.
    Find(ListQuery),
    /// Do something with the picked records, after a question when the action
    /// has one.
    Bulk(String, Vec<i64>),
    /// The rest of a [`Self::Bulk`] the user said yes to.
    Apply(String, Vec<i64>),
}

impl ListAction {
    /// Decode what a client sent.
    ///
    /// # Errors
    ///
    /// [`ActionError`] when the action is not one of these, or it names an id
    /// or a bulk action the list does not have.
    pub fn decode(
        sent: &ActionRef,
        fields: &[AdminField],
        actions: &[AdminAction],
    ) -> Result<Self, ActionError> {
        if sent.name() == "list.find" {
            let pairs = sent
                .fields()
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()));
            let mut query = ListQuery::read(pairs, fields);
            query.page = 1;
            return Ok(Self::Find(query));
        }
        let bad = |field: &str| ActionError::BadField {
            name: sent.name().to_owned(),
            field: field.to_owned(),
        };
        let run: fn(String, Vec<i64>) -> Self = match sent.name() {
            "list.bulk" => Self::Bulk,
            "list.apply" => Self::Apply,
            _ => return Err(ActionError::unknown(sent)),
        };
        let action: String = ActionError::parse_field(sent, "action")?;
        if !actions.iter().any(|own| own.name == action) {
            return Err(bad("action"));
        }
        let ids: Result<Vec<i64>, _> = sent.picked("ids").map(str::parse).collect();
        Ok(run(action, ids.map_err(|_| bad("ids"))?))
    }

    /// Answer the action. `apply` runs a bulk action and says how many records
    /// it changed.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when what was picked does not fit in one action.
    pub fn answer(
        &self,
        path: &str,
        actions: &[AdminAction],
        apply: impl FnOnce(&str, &[i64]) -> u64,
    ) -> Result<ActionOutcome, KeyError> {
        let note = |view: View| Ok(ActionOutcome::new().replace(note_key()?, view));
        let (name, ids) = match self {
            Self::Find(query) => {
                return Ok(ActionOutcome::new().effect(Effect::navigate(query.url(path))));
            }
            Self::Bulk(_, ids) | Self::Apply(_, ids) if ids.is_empty() => {
                return note(warning("Select at least one row first."));
            }
            Self::Bulk(name, ids) => {
                let asks = actions.iter().find(|own| own.name == name && own.confirm);
                if let Some(action) = asks {
                    let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
                    let rest = ActionRef::new("list.apply")?
                        .with("action", name)?
                        .with("ids", ids.join(" "))?;
                    let question = format!("Apply '{}' to {} record(s)?", action.label, ids.len());
                    return Ok(note(stack(Space::Xs, []))?.confirm(question, rest));
                }
                (name, ids)
            }
            Self::Apply(name, ids) => (name, ids),
        };
        let count = apply(name, ids);
        let said = format!("Applied '{name}' to {count} record(s).");
        Ok(ActionOutcome::new().effect(Effect::navigate_with(path, said)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::members;

    fn read(query: &str) -> ListQuery {
        let pairs: Vec<(String, String)> = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        let pairs = pairs.iter().map(|(n, v)| (n.as_str(), v.as_str()));
        ListQuery::read(pairs, &members::fields())
    }

    #[test]
    fn a_query_reads_what_its_url_says_and_drops_the_rest() {
        let query = read("q=a%26b+c&sort=name&dir=desc&filter.role=reader&page=3");
        assert_eq!(read(query.url("/").trim_start_matches("/?")), query);
        assert_eq!(query.search, "a&b c");

        let crafted = read(
            "sort=password&dir=down&page=0&filter.password=x&filter.name=y&filter.role=&debug=1",
        );
        assert_eq!(crafted, read(""));
        assert_eq!(crafted.url("/members"), "/members");
        // A column the list does not show cannot be sorted by either.
        assert_eq!(read("sort=bio").sort, None);
    }

    #[test]
    fn a_long_query_still_makes_a_page() {
        let query = read(&format!("q={}", "😀".repeat(5000)));
        let box_ = input(Key::new("q").expect("key"), "Search").value(&query.search);
        let action = ActionRef::new("list.find").expect("action");
        let parts = [box_.into(), submit("Search").into()];
        let search = form(
            Key::new("search").expect("key"),
            action,
            row(Space::Sm, parts),
        );
        assert_eq!(search.check(), Ok(()));
    }

    #[test]
    fn a_header_flips_the_order_and_goes_to_the_first_page() {
        let query = read("q=a&sort=name&dir=asc&page=2");
        let (href, order) = query.sorted_by("name", "/members");
        assert_eq!(href, "/members?q=a&sort=name&dir=desc");
        assert_eq!(order, Some(Order::Ascending));
        let (href, order) = query.sorted_by("seats", "/members");
        assert_eq!(href, "/members?q=a&sort=seats&dir=asc");
        assert_eq!(order, None);
    }

    #[test]
    fn a_record_with_no_id_shows_but_cannot_be_picked_or_opened() {
        let fields = members::fields();
        let actions = members::actions();
        let result = ListResult {
            records: vec![serde_json::json!({ "name": "Cy" })],
            total: 1,
            page: 1,
            per_page: 5,
        };
        let query = read("");
        let list = RecordList {
            name: "Member",
            plural: "Members",
            path: "/members",
            fields: &fields,
            actions: &actions,
            result: &result,
            query: &query,
        };
        let screen = autumn_view::headless::Screen::new(list.page().expect("keys")).expect("valid");
        screen.assert_visible("no id");
        screen.assert_absent("Edit");
        assert!(!screen.outline().contains("Select member"));
    }

    #[test]
    fn a_list_with_no_bulk_action_has_no_checkbox_and_no_form() {
        let fields = members::fields();
        let records = members::Members::default();
        let query = read("");
        let result = records.list(&query);
        let list = RecordList {
            name: "Member",
            plural: "Members",
            path: "/members",
            fields: &fields,
            actions: &[],
            result: &result,
            query: &query,
        };
        let screen = autumn_view::headless::Screen::new(list.page().expect("keys")).expect("valid");
        screen.assert_absent("With selected");
        screen.assert_visible("Ada Park");
    }
}
