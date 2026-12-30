//! Sample records for the ported record form, and a short list of them.
//!
//! The list is not a port: the form needs a page to come from and go to.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use autumn_admin_plugin::{AdminField, AdminFieldKind, SelectOption};
use autumn_view::{
    Key, KeyError, Level, Space, TableRow, View, card, heading, link, muted, row, stack, table,
    table_row, text,
};
use serde_json::{Map, Value, json};

use crate::record_form::RecordForm;

/// Where the list is served.
pub const PATH: &str = "/members";
/// Where the form posts.
pub const ACTION_PATH: &str = "/members/action";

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
        AdminField::new("name", AdminFieldKind::Text),
        AdminField::new("username", AdminFieldKind::Text).create_only(),
        AdminField::new("role", AdminFieldKind::Select(roles)),
        AdminField::new("active", AdminFieldKind::Boolean).optional(),
        AdminField::new("bio", AdminFieldKind::TextArea).optional(),
        AdminField::new("seats", AdminFieldKind::Integer),
        AdminField::new("discount", AdminFieldKind::Float).optional(),
        AdminField::new("joined_on", AdminFieldKind::Date),
        AdminField::new("next_review", AdminFieldKind::DateTime).optional(),
        AdminField::new("api_key", AdminFieldKind::Text)
            .label("API key")
            .optional()
            .encrypted(),
        AdminField::new("password", AdminFieldKind::Password),
        AdminField::new("settings", AdminFieldKind::Json).optional(),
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

/// The records, each with a link to its form.
///
/// # Errors
///
/// [`KeyError`] when an id cannot be a key.
pub fn list(members: &Members) -> Result<View, KeyError> {
    let rows: Result<Vec<TableRow>, KeyError> = members
        .all()
        .iter()
        .map(|(id, record)| {
            let show = |field: &str| record[field].as_str().unwrap_or_default().to_owned();
            let active = if record["active"] == true {
                "Yes"
            } else {
                "No"
            };
            Ok(table_row(
                Key::new(id.to_string())?,
                [
                    link(show("name"), format!("{PATH}/{id}/edit")),
                    text(show("role")),
                    text(active),
                    text(show("joined_on")),
                ],
            ))
        })
        .collect();
    Ok(stack(
        Space::Lg,
        [
            row(Space::Sm, [link("Admin", "/"), muted("›"), text("Members")]),
            heading(Level::H1, "Members"),
            link("New Member", format!("{PATH}/new")),
            card()
                .child(table(
                    Key::new("members")?,
                    ["Name", "Role", "Active", "Joined On"],
                    rows?,
                    "No members.",
                ))
                .into(),
        ],
    ))
}

/// The records, held in memory. A restart brings back the first two.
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
        Self(Mutex::new([(1, ada), (2, ben)].into()))
    }
}
