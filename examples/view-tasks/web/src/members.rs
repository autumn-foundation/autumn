//! Sample records for the ported record list and the ported record form.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use autumn_admin_plugin::{
    ActionStyle, AdminAction, AdminField, AdminFieldKind, ListResult, SelectOption, SortDirection,
};
use autumn_view::{KeyError, View};
use serde_json::{Map, Value, json};

use crate::record_form::RecordForm;
use crate::record_list::{ListQuery, RecordList};

/// Where the list is served.
pub const PATH: &str = "/members";
/// Where the form posts.
pub const ACTION_PATH: &str = "/members/action";
/// Where the forms of the list post.
pub const LIST_ACTION_PATH: &str = "/members/list/action";
/// How many records one page of the list shows.
const PER_PAGE: u64 = 5;

/// The fields of a member: one of each kind the admin panel has.
#[must_use]
pub fn fields() -> Vec<AdminField> {
    let roles = [
        ("owner", "Owner"),
        ("editor", "Editor"),
        ("reader", "Reader"),
    ]
    .map(|(value, label)| SelectOption {
        value: value.to_owned(),
        label: label.to_owned(),
    })
    .to_vec();
    vec![
        AdminField::new("id", AdminFieldKind::Hidden),
        AdminField::new("name", AdminFieldKind::Text).searchable(),
        AdminField::new("username", AdminFieldKind::Text)
            .create_only()
            .searchable()
            .hide_from_list(),
        AdminField::new("role", AdminFieldKind::Select(roles)).filterable(),
        AdminField::new("active", AdminFieldKind::Boolean).optional(),
        AdminField::new("bio", AdminFieldKind::TextArea)
            .optional()
            .hide_from_list(),
        AdminField::new("seats", AdminFieldKind::Integer),
        AdminField::new("discount", AdminFieldKind::Float)
            .optional()
            .hide_from_list(),
        AdminField::new("joined_on", AdminFieldKind::Date),
        AdminField::new("next_review", AdminFieldKind::DateTime)
            .optional()
            .hide_from_list(),
        AdminField::new("api_key", AdminFieldKind::Text)
            .label("API key")
            .optional()
            .encrypted(),
        AdminField::new("password", AdminFieldKind::Password),
        AdminField::new("settings", AdminFieldKind::Json)
            .optional()
            .hide_from_list(),
    ]
}

/// The create form, or the edit form of `record`.
#[must_use]
pub fn form(id: Option<i64>, record: Option<&Value>) -> RecordForm<'_> {
    RecordForm {
        name: "Member",
        plural: "Members",
        list: PATH,
        fields: fields(),
        id,
        record,
    }
}

/// What a user can do with the members they pick.
#[must_use]
pub fn actions() -> Vec<AdminAction> {
    let action = |name, label: &str, style, confirm| AdminAction {
        name,
        label: label.to_owned(),
        style,
        confirm,
    };
    vec![
        action("delete", "Delete selected", ActionStyle::Danger, true),
        action(
            "deactivate",
            "Deactivate selected",
            ActionStyle::Default,
            false,
        ),
    ]
}

/// The list of the records that `query` names.
///
/// # Errors
///
/// [`KeyError`] when an id cannot be a key.
pub fn list(members: &Members, query: &ListQuery) -> Result<View, KeyError> {
    RecordList {
        name: "Member",
        plural: "Members",
        path: PATH,
        fields: &fields(),
        actions: &actions(),
        result: &members.list(query),
        query,
    }
    .page()
}

/// Whether `record` holds `query` in a field a user can search.
fn found(record: &Value, query: &str, fields: &[AdminField]) -> bool {
    let query = query.to_lowercase();
    fields.iter().any(|field| {
        let text = record[field.name].as_str().unwrap_or_default();
        field.searchable && text.to_lowercase().contains(&query)
    })
}

/// The order of two values of one column. An empty one comes first.
fn compare(a: &Value, b: &Value) -> Ordering {
    let number = |value: &Value| value.as_f64();
    match (a, b) {
        (Value::String(a), Value::String(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        _ => match (number(a), number(b)) {
            (Some(a), Some(b)) => a.total_cmp(&b),
            (a, b) => a.is_some().cmp(&b.is_some()),
        },
    }
}

/// The records, held in memory. A restart brings back the samples.
#[derive(Debug)]
pub struct Members(Mutex<BTreeMap<i64, Value>>);

impl Members {
    /// Every record, by id.
    #[must_use]
    pub fn all(&self) -> BTreeMap<i64, Value> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The page of records that `query` names.
    #[must_use]
    pub fn list(&self, query: &ListQuery) -> ListResult {
        let fields = fields();
        let mut records: Vec<Value> = self
            .all()
            .into_values()
            .filter(|record| query.search.is_empty() || found(record, &query.search, &fields))
            .filter(|record| {
                let mut filters = query.filters.iter();
                filters.all(|(column, value)| record[column].as_str() == Some(value))
            })
            .collect();
        if let Some(column) = &query.sort {
            records.sort_by(|a, b| {
                let order = compare(&a[column], &b[column]);
                match query.dir {
                    SortDirection::Asc => order,
                    SortDirection::Desc => order.reverse(),
                }
            });
        }
        let total = u64::try_from(records.len()).unwrap_or(u64::MAX);
        let size = usize::try_from(PER_PAGE).unwrap_or(usize::MAX);
        let before = usize::try_from(query.page - 1).unwrap_or(usize::MAX);
        ListResult {
            records: records
                .into_iter()
                .skip(before.saturating_mul(size))
                .take(size)
                .collect(),
            total,
            page: query.page,
            per_page: PER_PAGE,
        }
    }

    /// Run the bulk action `name` on the records `ids`, and say how many it
    /// changed.
    pub fn apply(&self, name: &str, ids: &[i64]) -> u64 {
        let mut records = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut done = |id: &&i64| match (name, records.get_mut(*id)) {
            ("delete", Some(_)) => records.remove(*id).is_some(),
            ("deactivate", Some(record)) => {
                record["active"] = Value::Bool(false);
                true
            }
            _ => false,
        };
        let count = ids.iter().filter(&mut done).count();
        drop(records);
        u64::try_from(count).unwrap_or(u64::MAX)
    }

    /// The record `id`.
    #[must_use]
    pub fn get(&self, id: i64) -> Option<Value> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .cloned()
    }

    /// Write `data` over the record `id`, or into a new one. `false` when
    /// the record is gone.
    pub fn save(&self, id: Option<i64>, data: Map<String, Value>) -> bool {
        let mut records = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let record = if let Some(id) = id {
            records.get_mut(&id)
        } else {
            let next = records.last_key_value().map_or(1, |(id, _)| id + 1);
            Some(records.entry(next).or_insert_with(|| json!({ "id": next })))
        };
        let Some(record) = record.and_then(Value::as_object_mut) else {
            return false;
        };
        record.extend(data);
        true
    }
}

impl Default for Members {
    fn default() -> Self {
        let ada = json!({
            "id": 1,
            "name": "Ada Park",
            "username": "ada",
            "role": "owner",
            "active": true,
            "bio": "Runs the north office.\nWorks from home on Fridays.",
            "seats": 12,
            "discount": 7.5,
            "joined_on": "2025-03-09",
            "next_review": "2026-02-01T09:30:00Z",
            "api_key": "sk-sample-ada",
            "password": "stored-hash",
            "settings": { "theme": "dark", "digest": ["mon", "thu"] },
        });
        let ben = json!({
            "id": 2,
            "name": "Ben Osei",
            "username": "ben",
            "role": "reader",
            "active": false,
            "bio": null,
            "seats": 1,
            "discount": null,
            "joined_on": "2025-11-20",
            "next_review": null,
            "api_key": null,
            "password": "stored-hash",
            "settings": null,
        });
        let rest = [
            (3, "Cleo Marsh", "editor", true, 4, "2024-07-01"),
            (4, "Dev Rao", "reader", true, 2, "2026-02-14"),
            (5, "Ewa Lind", "editor", false, 7, "2025-06-30"),
            (6, "Finn Oduya", "reader", true, 1, "2026-05-05"),
            (7, "Gita Sol", "owner", true, 20, "2023-10-12"),
            (8, "Hugo Brandt", "reader", false, 3, "2025-01-08"),
            (9, "Ines Costa", "editor", true, 5, "2026-08-19"),
            (10, "Jon Wells", "reader", true, 2, "2024-12-03"),
            (11, "Kaya Demir", "reader", true, 6, "2026-09-27"),
            (12, "Leo Hart", "editor", true, 9, "2025-04-16"),
        ]
        .map(|(id, name, role, active, seats, joined_on)| {
            let record = json!({
                "id": id,
                "name": name,
                "username": name.split(' ').next().unwrap_or_default().to_lowercase(),
                "role": role,
                "active": active,
                "seats": seats,
                "joined_on": joined_on,
                "password": "stored-hash",
            });
            (id, record)
        });
        Self(Mutex::new(
            [(1, ada), (2, ben)].into_iter().chain(rest).collect(),
        ))
    }
}
