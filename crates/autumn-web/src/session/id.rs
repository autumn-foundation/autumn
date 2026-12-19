//! The session id, a bearer secret with a redacted `Debug` (ADR 0061).

use std::borrow::Borrow;
use std::fmt;

/// The id a session is stored under and the session cookie carries.
///
/// Whoever holds this value holds the session, so `Debug` prints
/// `SessionId(<redacted>)` and the type has no `Display`, `Serialize` or
/// column mapping. Read the text with [`as_str`](Self::as_str) where a store
/// or a cookie needs it.
///
/// The type does not validate. A store gets back exactly the text the cookie
/// carried.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(String);

impl SessionId {
    /// Wrap a session id.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The id as an owned string.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Debug for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionId(<redacted>)")
    }
}

impl From<String> for SessionId {
    fn from(id: String) -> Self {
        Self(id)
    }
}

impl From<&str> for SessionId {
    fn from(id: &str) -> Self {
        Self(id.to_owned())
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> Self {
        id.0
    }
}

impl AsRef<str> for SessionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for SessionId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for SessionId {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for SessionId {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<String> for SessionId {
    fn eq(&self, other: &String) -> bool {
        &self.0 == other
    }
}

impl PartialEq<SessionId> for str {
    fn eq(&self, other: &SessionId) -> bool {
        self == other.0
    }
}

impl PartialEq<SessionId> for &str {
    fn eq(&self, other: &SessionId) -> bool {
        *self == other.0
    }
}

impl PartialEq<SessionId> for String {
    fn eq(&self, other: &SessionId) -> bool {
        *self == other.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn debug_never_prints_the_id() {
        let id = SessionId::new("secret-session-token");
        let text = format!("{id:?} {:?} {:?}", Some(&id), vec![id.clone()]);
        assert!(!text.contains("secret-session-token"), "{text}");
        assert_eq!(format!("{id:?}"), "SessionId(<redacted>)");
    }

    #[test]
    fn text_round_trips_unchanged() {
        let id = SessionId::from("  odd id  ".to_owned());
        assert_eq!(id.as_str(), "  odd id  ");
        assert_eq!(id.clone().into_string(), "  odd id  ");
        assert_eq!(String::from(id), "  odd id  ");
    }

    #[test]
    fn compares_with_text_both_ways() {
        let id = SessionId::from("sid-1");
        assert_eq!(id, "sid-1");
        assert_eq!(id, *"sid-1");
        assert_eq!(id, "sid-1".to_owned());
        assert_eq!("sid-1", id);
        assert_eq!(*"sid-1", id);
        assert_eq!("sid-1".to_owned(), id);
        assert_ne!(id, "sid-2");
    }

    #[test]
    fn a_map_keyed_by_id_is_read_by_str() {
        let mut map = HashMap::new();
        map.insert(SessionId::from("sid-1"), 1);
        assert_eq!(map.get("sid-1"), Some(&1));
        assert_eq!(map.get("sid-2"), None);
    }
}
