//! What a button asks the app to do.
//!
//! An app declares its actions as its own enum and implements [`Action`]. A
//! view holds the encoded form, an [`ActionRef`]: a name and string fields.
//! That form crosses every boundary the same way: as `hx-vals` on the web, as
//! JSON to a native client, and as a value a headless test clicks.

use std::fmt;

use crate::key::{KeyError, check};

/// An encoded action: a name and its fields.
///
/// The name is 1 to 64 bytes of `a-z`, `0-9`, `-`, `_` and `.`. Field names
/// follow the same rule. Values are any text. Fields keep their order.
///
/// ```
/// use autumn_view::ActionRef;
///
/// let action = ActionRef::new("task.delete")?.with("id", "7")?;
/// assert_eq!(action.name(), "task.delete");
/// assert_eq!(action.get("id"), Some("7"));
/// # Ok::<(), autumn_view::KeyError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(
        try_from = "wire_form::ActionRefWire",
        into = "wire_form::ActionRefWire"
    )
)]
pub struct ActionRef {
    name: String,
    fields: Vec<(String, String)>,
}

/// The path a screen's actions post to when the server names no other.
///
/// The HTML renderer's buttons post here by default
/// (`html::HtmlOptions::default`), and a native client posts here for a
/// screen whose response carries no `wire::ACTION_PATH_HEADER`.
pub const DEFAULT_ACTION_PATH: &str = "/_view/action";

/// The largest number of fields one action carries.
pub const MAX_FIELDS: usize = 32;

/// The longest field value, in bytes. It holds one full
/// [`Format::Area`](crate::Format::Area).
pub const MAX_VALUE_LEN: usize = 48 << 10;

/// The most bytes the values of one action hold together.
pub const MAX_VALUES_LEN: usize = 256 << 10;

/// What a checked checkbox sends.
pub(crate) const CHECKED: &str = "true";

const fn name_byte(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
}

impl ActionRef {
    /// An action with no fields.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when the name breaks the rule above.
    pub fn new(name: impl Into<String>) -> Result<Self, KeyError> {
        let name = name.into();
        check(&name, name_byte)?;
        Ok(Self {
            name,
            fields: Vec::new(),
        })
    }

    /// Add a field. A second field of the same name replaces the first.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when the field name breaks the name rule, the value is
    /// longer than [`MAX_VALUE_LEN`], the values are together longer than
    /// [`MAX_VALUES_LEN`], or the action already has [`MAX_FIELDS`] fields.
    pub fn with(
        mut self,
        field: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<Self, KeyError> {
        let field = field.into();
        let value = value.into();
        check(&field, name_byte)?;
        if value.len() > MAX_VALUE_LEN {
            return Err(KeyError::TooLong(value.len()));
        }
        let others = self.fields.iter().filter(|(name, _)| *name != field);
        let total = others.map(|(_, value)| value.len()).sum::<usize>() + value.len();
        if total > MAX_VALUES_LEN {
            return Err(KeyError::TooLong(total));
        }
        if let Some(slot) = self.fields.iter_mut().find(|(name, _)| *name == field) {
            slot.1 = value;
            return Ok(self);
        }
        if self.fields.len() >= MAX_FIELDS {
            return Err(KeyError::TooLong(self.fields.len() + 1));
        }
        self.fields.push((field, value));
        Ok(self)
    }

    /// The action's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The value of one field.
    #[must_use]
    pub fn get(&self, field: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(name, _)| name == field)
            .map(|(_, value)| value.as_str())
    }

    /// Whether the [`View::Checkbox`](crate::View::Checkbox) `field` was
    /// checked. An unchecked one sends no field, as in an HTML form.
    #[must_use]
    pub fn checked(&self, field: &str) -> bool {
        self.get(field) == Some(CHECKED)
    }

    /// The keys of the rows picked in the table that sends `field`, in the
    /// order of the rows: see [`Picks`](crate::Picks). None when no row was.
    pub fn picked(&self, field: &str) -> impl Iterator<Item = &str> {
        let keys = self.get(field).unwrap_or_default().split(' ');
        keys.filter(|key| !key.is_empty())
    }

    /// Every field, in order.
    #[must_use]
    pub fn fields(&self) -> &[(String, String)] {
        &self.fields
    }
}

impl fmt::Display for ActionRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        for (i, (name, value)) in self.fields.iter().enumerate() {
            f.write_str(if i == 0 { "(" } else { ", " })?;
            write!(f, "{name}={value:?}")?;
        }
        if !self.fields.is_empty() {
            f.write_str(")")?;
        }
        Ok(())
    }
}

/// An app's typed actions.
///
/// ```
/// use autumn_view::{Action, ActionError, ActionRef};
///
/// #[derive(Debug, PartialEq)]
/// enum Todo {
///     Delete(u32),
/// }
///
/// impl Action for Todo {
///     fn to_ref(&self) -> ActionRef {
///         match self {
///             Self::Delete(id) => ActionRef::new("delete")
///                 .and_then(|a| a.with("id", id.to_string()))
///                 .expect("static name and field"),
///         }
///     }
///
///     fn from_ref(action: &ActionRef) -> Result<Self, ActionError> {
///         match action.name() {
///             "delete" => Ok(Self::Delete(ActionError::parse_field(action, "id")?)),
///             _ => Err(ActionError::unknown(action)),
///         }
///     }
/// }
///
/// let encoded = Todo::Delete(3).to_ref();
/// assert_eq!(Todo::from_ref(&encoded), Ok(Todo::Delete(3)));
/// ```
pub trait Action: Sized {
    /// Encode the action for a view.
    fn to_ref(&self) -> ActionRef;

    /// Decode an action a client sent.
    ///
    /// # Errors
    ///
    /// [`ActionError`] when the name is not one of the app's actions, or a
    /// field is missing or does not parse. A client chooses what it sends, so
    /// this is the trust boundary: the app runs only what decodes here.
    fn from_ref(action: &ActionRef) -> Result<Self, ActionError>;
}

/// Why an [`ActionRef`] did not decode into an app action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionError {
    /// The app has no action of this name.
    Unknown {
        /// The name the client sent.
        name: String,
    },
    /// A field the action needs is missing.
    MissingField {
        /// The action.
        name: String,
        /// The field.
        field: String,
    },
    /// A field did not parse.
    BadField {
        /// The action.
        name: String,
        /// The field.
        field: String,
    },
}

impl ActionError {
    /// The error for a name the app does not know.
    #[must_use]
    pub fn unknown(action: &ActionRef) -> Self {
        Self::Unknown {
            name: action.name().to_owned(),
        }
    }

    /// Read and parse one field.
    ///
    /// # Errors
    ///
    /// [`ActionError::MissingField`] or [`ActionError::BadField`].
    pub fn parse_field<T: std::str::FromStr>(action: &ActionRef, field: &str) -> Result<T, Self> {
        let raw = action.get(field).ok_or_else(|| Self::MissingField {
            name: action.name().to_owned(),
            field: field.to_owned(),
        })?;
        raw.parse().map_err(|_| Self::BadField {
            name: action.name().to_owned(),
            field: field.to_owned(),
        })
    }
}

impl fmt::Display for ActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown { name } => write!(f, "no action named {name:?}"),
            Self::MissingField { name, field } => {
                write!(f, "action {name:?} needs field {field:?}")
            }
            Self::BadField { name, field } => write!(f, "action {name:?} has a bad {field:?}"),
        }
    }
}

impl std::error::Error for ActionError {}

#[cfg(feature = "wire")]
mod wire_form {
    //! The serde form of [`ActionRef`], checked on the way in.

    use super::{ActionRef, KeyError};

    use std::fmt;

    #[derive(serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct ActionRefWire {
        name: String,
        #[serde(default)]
        fields: Vec<(String, String)>,
    }

    /// Why a decoded action was refused. A form post is refused for the same
    /// reasons, so a JSON client and a browser cannot disagree on an action.
    #[derive(Debug)]
    pub enum Refused {
        Key(KeyError),
        TooManyFields(usize),
        Repeated(String),
    }

    impl fmt::Display for Refused {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Key(err) => err.fmt(f),
                Self::TooManyFields(n) => {
                    write!(f, "{n} fields, over the cap of {}", super::MAX_FIELDS)
                }
                Self::Repeated(field) => write!(f, "field {field:?} is sent more than once"),
            }
        }
    }

    impl TryFrom<ActionRefWire> for ActionRef {
        type Error = Refused;

        fn try_from(wire: ActionRefWire) -> Result<Self, Self::Error> {
            let mut action = Self::new(wire.name).map_err(Refused::Key)?;
            if wire.fields.len() > super::MAX_FIELDS {
                return Err(Refused::TooManyFields(wire.fields.len()));
            }
            for (field, value) in wire.fields {
                if action.get(&field).is_some() {
                    return Err(Refused::Repeated(field));
                }
                action = action.with(field, value).map_err(Refused::Key)?;
            }
            Ok(action)
        }
    }

    impl From<ActionRef> for ActionRefWire {
        fn from(action: ActionRef) -> Self {
            Self {
                name: action.name,
                fields: action.fields,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_allow_dots_and_underscores() {
        assert!(ActionRef::new("task.toggle_all").is_ok());
        assert!(ActionRef::new("Task").is_err());
        assert!(ActionRef::new("").is_err());
    }

    #[test]
    fn a_repeated_field_replaces_the_first() {
        let action = ActionRef::new("a")
            .and_then(|a| a.with("id", "1"))
            .and_then(|a| a.with("id", "2"));
        assert_eq!(
            action.map(|a| a.fields().to_vec()),
            Ok(vec![("id".into(), "2".into())])
        );
    }

    #[test]
    fn fields_and_values_are_bounded() {
        let mut action = ActionRef::new("a").expect("valid name");
        for i in 0..MAX_FIELDS {
            action = action
                .with(format!("f{i}"), "v")
                .expect("under the field cap");
        }
        assert!(action.with("extra", "v").is_err());
        assert!(
            ActionRef::new("a")
                .and_then(|a| a.with("v", "x".repeat(MAX_VALUE_LEN + 1)))
                .is_err()
        );
    }

    #[test]
    fn the_values_of_an_action_are_bounded_together() {
        let big = || "x".repeat(MAX_VALUE_LEN);
        let mut action = ActionRef::new("a").expect("valid");
        for field in ["a", "b", "c", "d", "e"] {
            action = action.with(field, big()).expect("five fit");
        }
        assert!(action.clone().with("f", big()).is_err());
        // A value that replaces one does not count twice.
        assert!(action.with("e", big()).is_ok());
    }

    #[test]
    fn a_checkbox_is_checked_only_by_its_own_value() {
        let action = ActionRef::new("a")
            .and_then(|a| a.with("on", "true"))
            .and_then(|a| a.with("off", "false"))
            .expect("valid");
        assert!(action.checked("on"));
        assert!(!action.checked("off"));
        assert!(!action.checked("missing"));
    }

    #[test]
    fn display_shows_name_and_fields() {
        let action = ActionRef::new("del").and_then(|a| a.with("id", "7"));
        assert_eq!(
            action.map(|a| a.to_string()),
            Ok("del(id=\"7\")".to_owned())
        );
    }

    #[test]
    fn parse_field_reports_missing_and_bad() {
        let action = ActionRef::new("del")
            .and_then(|a| a.with("id", "x"))
            .expect("valid");
        assert_eq!(
            ActionError::parse_field::<u32>(&action, "id"),
            Err(ActionError::BadField {
                name: "del".into(),
                field: "id".into()
            })
        );
        assert_eq!(
            ActionError::parse_field::<u32>(&action, "other"),
            Err(ActionError::MissingField {
                name: "del".into(),
                field: "other".into()
            })
        );
    }
}
