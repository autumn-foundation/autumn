//! The admin panel's create and edit form, ported to a `View`.
//!
//! The original is `model_form_page` in autumn-admin-plugin, written in maud.
//! This one draws the same [`AdminField`] list, so it can show any admin
//! model. [`RecordForm::page`] is the port. [`RecordForm::read`] checks what
//! the user sent, which the original leaves to the browser and the model.

use autumn_admin_plugin::{AdminField, AdminFieldKind};
use autumn_view::{
    ActionError, ActionOutcome, ActionRef, Effect, Format, Key, KeyError, Space, Variant, View,
    card, checkbox, choice, form, input, link, link_button, muted, region, row, select, stack,
    strong, submit, text,
};
use serde_json::{Map, Value};

/// The region the form is in, and the form itself.
const RECORD: &str = "record";
/// The action of the create form.
const CREATE: &str = "record.create";
/// The action of the edit form.
const UPDATE: &str = "record.update";
/// The action field that names the record. No control has a `_` in its name.
const ID: &str = "_id";
/// How a date control writes its value.
const DATE: &str = "%Y-%m-%d";
/// How a date and time control writes its value.
const DATE_TIME: &str = "%Y-%m-%dT%H:%M";
/// What stands for a value the server does not show.
const MASK: &str = "••••••••";

/// The create or edit form of one admin model.
#[derive(Debug, Clone)]
pub struct RecordForm<'a> {
    /// What one record is called, such as `Member`.
    pub name: &'a str,
    /// What the records are called, such as `Members`.
    pub plural: &'a str,
    /// Where the list of records is.
    pub list: &'a str,
    /// The model's fields.
    pub fields: Vec<AdminField>,
    /// The record to edit. `None` makes a new one.
    pub id: Option<i64>,
    /// What the record holds now.
    pub record: Option<&'a Value>,
}

/// Why one field was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The field.
    pub field: &'static str,
    /// What to tell the user.
    pub message: String,
}

/// The record an action is about: `None` for a new one.
///
/// # Errors
///
/// [`ActionError`] when the action is not one of a record form, or its id is
/// not a number.
pub fn target(action: &ActionRef) -> Result<Option<i64>, ActionError> {
    match action.name() {
        CREATE => Ok(None),
        UPDATE => ActionError::parse_field(action, ID).map(Some),
        _ => Err(ActionError::unknown(action)),
    }
}

impl RecordForm<'_> {
    /// The page's title.
    #[must_use]
    pub fn title(&self) -> String {
        let verb = if self.id.is_some() { "Edit" } else { "New" };
        format!("{verb} {}", self.name)
    }

    /// The page.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when a field's name cannot be an action field.
    pub fn page(&self) -> Result<View, KeyError> {
        Ok(stack(
            Space::Lg,
            [
                row(
                    Space::Sm,
                    [
                        link("Admin", "/"),
                        muted("›"),
                        link(self.plural, self.list),
                        muted("›"),
                        text(self.title()),
                    ],
                ),
                region(Key::new(RECORD)?, self.card(None, &[])?),
            ],
        ))
    }

    /// The form again, with what the user sent and why it was refused. The
    /// focus goes to the first field to correct.
    ///
    /// # Errors
    ///
    /// As [`Self::page`].
    pub fn refused(
        &self,
        sent: &ActionRef,
        problems: &[Problem],
    ) -> Result<ActionOutcome, KeyError> {
        let mut outcome =
            ActionOutcome::new().replace(Key::new(RECORD)?, self.card(Some(sent), problems)?);
        if let Some(problem) = problems.first() {
            outcome = outcome.effect(Effect::Focus {
                form: Key::new(RECORD)?,
                input: control_name(problem.field)?,
            });
        }
        Ok(outcome)
    }

    /// Read the fields the form lets a user write. Any other field sent is
    /// dropped, so a changed form cannot write one.
    ///
    /// # Errors
    ///
    /// Each field that was refused, in the form's order.
    pub fn read(&self, sent: &ActionRef) -> Result<Map<String, Value>, Vec<Problem>> {
        let mut data = Map::new();
        let mut problems = Vec::new();
        for field in self.fields.iter().filter(|field| self.writable(field)) {
            if self.keeps(field, sent) {
                continue;
            }
            match value(field, sent) {
                Ok(value) => {
                    data.insert(field.name.to_owned(), value);
                }
                Err(message) => problems.push(Problem {
                    field: field.name,
                    message,
                }),
            }
        }
        if problems.is_empty() {
            Ok(data)
        } else {
            Err(problems)
        }
    }

    /// Whether the user can write `field` here.
    fn writable(&self, field: &AdminField) -> bool {
        field.editable
            && !matches!(field.kind, AdminFieldKind::Hidden)
            && !confidential(field)
            && !(self.id.is_some() && (field.create_only || field.encrypted))
    }

    /// Whether a blank `field` keeps what the record has.
    fn keeps(&self, field: &AdminField, sent: &ActionRef) -> bool {
        self.may_stay_blank(field) && typed(field, sent).is_empty()
    }

    /// Whether `field` is a stored password. Its control starts empty, so an
    /// edit form must take an empty one.
    const fn may_stay_blank(&self, field: &AdminField) -> bool {
        self.id.is_some() && matches!(field.kind, AdminFieldKind::Password)
    }

    /// What to tell the user once the form is saved.
    #[must_use]
    pub fn saved(&self) -> String {
        self.id.map_or_else(
            || format!("{} created.", self.name),
            |id| format!("{} #{id} updated.", self.name),
        )
    }

    fn card(&self, sent: Option<&ActionRef>, problems: &[Problem]) -> Result<View, KeyError> {
        let mut parts = Vec::new();
        for field in self
            .fields
            .iter()
            .filter(|field| field.editable && !matches!(field.kind, AdminFieldKind::Hidden))
        {
            parts.push(if self.writable(field) {
                let error = problems
                    .iter()
                    .find(|problem| problem.field == field.name)
                    .map(|problem| problem.message.as_str());
                self.control(field, sent, error)?
            } else {
                self.locked(field)
            });
        }
        let save = if self.id.is_some() {
            "Save Changes"
        } else {
            "Create"
        };
        parts.push(row(
            Space::Md,
            [
                submit(save).into(),
                link_button("Cancel", self.list, Variant::Secondary),
            ],
        ));
        let action = match self.id {
            Some(id) => ActionRef::new(UPDATE)?.with(ID, id.to_string())?,
            None => ActionRef::new(CREATE)?,
        };
        Ok(card()
            .title(self.title())
            .child(form(Key::new(RECORD)?, action, stack(Space::Md, parts)))
            .into())
    }

    /// A field the user reads but cannot write.
    fn locked(&self, field: &AdminField) -> View {
        let hidden = confidential(field) || field.encrypted;
        let value = if hidden {
            MASK.to_owned()
        } else {
            self.stored(field)
        };
        let why = if confidential(field) {
            "Sealed for its owner. The server cannot read or write it."
        } else if self.id.is_some() && field.create_only {
            "This field cannot be changed after creation."
        } else {
            "Encrypted at rest. Managed outside the admin."
        };
        stack(Space::Xs, [strong(&field.label), text(value), muted(why)])
    }

    fn control(
        &self,
        field: &AdminField,
        sent: Option<&ActionRef>,
        error: Option<&str>,
    ) -> Result<View, KeyError> {
        let name = control_name(field.name)?;
        let label = field.label.clone();
        let required = field.required && !self.may_stay_blank(field);
        if matches!(field.kind, AdminFieldKind::Boolean) {
            let checked = sent.map_or_else(
                || self.stored(field) == "true",
                |sent| sent.checked(&dashed(field.name)),
            );
            return Ok(checkbox(name, label, checked));
        }
        // A secret the user typed does not come back in the answer.
        let shown = match sent {
            _ if field.encrypted => String::new(),
            Some(sent) => typed(field, sent).to_owned(),
            None => self.stored(field),
        };
        if let AdminFieldKind::Select(options) = &field.kind {
            let mut select = select(
                name,
                label,
                std::iter::once(choice("", "— Select —"))
                    .chain(options.iter().map(|o| choice(&o.value, &o.label))),
            )
            .required(required);
            if options.iter().any(|option| option.value == shown) {
                select = select.value(shown);
            }
            if let Some(error) = error {
                select = select.error(error);
            }
            return Ok(select.into());
        }
        let mut input = input(name, label)
            .format(format_of(&field.kind))
            .required(required)
            .value(shown);
        if self.may_stay_blank(field) {
            input = input.hint("Leave blank to keep current");
        }
        if let Some(error) = error {
            input = input.error(error);
        }
        Ok(input.into())
    }

    /// What the record holds in `field`, as its control shows it.
    fn stored(&self, field: &AdminField) -> String {
        let value = self.record.and_then(|record| record.get(field.name));
        match (value, &field.kind) {
            (None, _) => String::new(),
            // A required JSON column can hold `null` itself.
            (Some(Value::Null), kind) if !(field.required && is_json(kind)) => String::new(),
            (Some(Value::String(text)), AdminFieldKind::Date) => local(text, DATE),
            (Some(Value::String(text)), AdminFieldKind::DateTime) => local(text, DATE_TIME),
            // A JSON text keeps its quotes, so a save reads the same value.
            (Some(Value::String(text)), kind) if !is_json(kind) => text.clone(),
            (Some(value), _) => value.to_string(),
        }
    }
}

/// The control of the field `name`. A key has no `_`, and a column has no
/// `-`, so no two columns share a control.
fn control_name(name: &str) -> Result<Key, KeyError> {
    Key::new(dashed(name))
}

fn dashed(name: &str) -> String {
    name.replace('_', "-")
}

/// The text sent for `field`. Empty when nothing was.
fn typed<'a>(field: &AdminField, sent: &'a ActionRef) -> &'a str {
    sent.get(&dashed(field.name)).unwrap_or_default()
}

const fn is_json(kind: &AdminFieldKind) -> bool {
    matches!(kind, AdminFieldKind::Json)
}

fn confidential(field: &AdminField) -> bool {
    autumn_web::confidential::is_confidential_column_name(field.name)
}

const fn format_of(kind: &AdminFieldKind) -> Format {
    match kind {
        AdminFieldKind::TextArea => Format::Area,
        AdminFieldKind::Json => Format::Code,
        AdminFieldKind::Integer => Format::Integer,
        AdminFieldKind::Float => Format::Decimal,
        AdminFieldKind::Date => Format::Date,
        AdminFieldKind::DateTime => Format::DateTime,
        AdminFieldKind::Password => Format::Password,
        AdminFieldKind::Text
        | AdminFieldKind::Boolean
        | AdminFieldKind::Select(_)
        | AdminFieldKind::Hidden => Format::Line,
    }
}

/// A stored date or time as its control writes it. An offset is dropped and
/// the clock is kept, so a save with no change does not move the time. A text
/// that is no date stays as it is.
fn local(text: &str, format: &str) -> String {
    let Ok(pieces) = jiff::fmt::temporal::Pieces::parse(text) else {
        return text.to_owned();
    };
    let time = pieces.time().unwrap_or_else(jiff::civil::Time::midnight);
    pieces.date().to_datetime(time).strftime(format).to_string()
}

/// The value sent for `field`, or why it is refused.
fn value(field: &AdminField, sent: &ActionRef) -> Result<Value, String> {
    if matches!(field.kind, AdminFieldKind::Boolean) {
        return Ok(sent.checked(&dashed(field.name)).into());
    }
    let text = typed(field, sent);
    if text.trim().is_empty() {
        return match (&field.kind, field.required) {
            (AdminFieldKind::Select(_), true) => Err("Choose an option.".to_owned()),
            (_, true) => Err("Fill in this field.".to_owned()),
            (_, false) => Ok(Value::Null),
        };
    }
    let trimmed = text.trim();
    match &field.kind {
        AdminFieldKind::Integer => trimmed
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| "Enter a whole number.".to_owned()),
        AdminFieldKind::Float => trimmed
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| "Enter a number.".to_owned()),
        AdminFieldKind::Date => jiff::civil::Date::strptime(DATE, trimmed)
            .map(|_| trimmed.into())
            .map_err(|_| "Enter a date as YYYY-MM-DD.".to_owned()),
        AdminFieldKind::DateTime => jiff::civil::DateTime::strptime(DATE_TIME, trimmed)
            .map(|_| trimmed.into())
            .map_err(|_| "Enter a date and time as YYYY-MM-DDTHH:MM.".to_owned()),
        AdminFieldKind::Json => {
            serde_json::from_str(text).map_err(|err| format!("This is not valid JSON: {err}."))
        }
        AdminFieldKind::Select(options) if !options.iter().any(|o| o.value == text) => {
            Err("Choose an option.".to_owned())
        }
        _ => Ok(text.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{DATE, DATE_TIME, local};
    use crate::members::{self, Members};

    #[test]
    fn a_stored_time_shows_its_own_clock() {
        for text in [
            "2026-02-01T09:30",
            "2026-02-01T09:30:00",
            "2026-02-01T09:30:12.5Z",
            "2026-02-01T09:30:00+05:30",
        ] {
            assert_eq!(local(text, DATE_TIME), "2026-02-01T09:30", "{text}");
            assert_eq!(local(text, DATE), "2026-02-01", "{text}");
        }
        assert_eq!(local("2026-02-01", DATE), "2026-02-01");
        assert_eq!(local("soon", DATE), "soon");
    }

    #[test]
    fn both_forms_are_views_every_client_can_draw() {
        let record = Members::default().get(1).expect("a sample");
        for form in [
            members::form(None, None),
            members::form(Some(1), Some(&record)),
        ] {
            let page = form.page().expect("valid field names");
            assert_eq!(page.check(), Ok(()));
            assert!(page.is_portable());
        }
    }
}
