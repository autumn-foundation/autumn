//! Stable names: region keys, list item keys and action names.

use std::fmt;

/// The longest key or action name, in bytes.
pub const MAX_KEY_LEN: usize = 64;

/// A stable key for a region or a list item.
///
/// A key is 1 to 64 bytes of lowercase ASCII letters, digits and `-`. The HTML
/// renderer writes it into an `id`, and a native client stores state under it,
/// so it never needs escaping and never changes meaning between targets.
///
/// ```
/// use autumn_view::Key;
///
/// assert!(Key::new("task-list").is_ok());
/// assert!(Key::new("Task List").is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "String", into = "String")
)]
pub struct Key(String);

impl Key {
    /// Check `key` and wrap it.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when `key` is empty, longer than [`MAX_KEY_LEN`], or holds
    /// a byte other than `a-z`, `0-9` or `-`.
    pub fn new(key: impl Into<String>) -> Result<Self, KeyError> {
        let key = key.into();
        check(&key, |b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
        })?;
        Ok(Self(key))
    }

    /// The key as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for Key {
    type Error = KeyError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Key> for String {
    fn from(key: Key) -> Self {
        key.0
    }
}

/// Why a key or an action name was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// It was empty.
    Empty,
    /// It was longer than [`MAX_KEY_LEN`] bytes.
    TooLong(usize),
    /// It held a byte outside its alphabet, at this offset.
    BadByte(usize),
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("a key may not be empty"),
            Self::TooLong(len) => write!(f, "a key is at most {MAX_KEY_LEN} bytes, not {len}"),
            Self::BadByte(at) => {
                write!(f, "a key holds a byte outside its alphabet at offset {at}")
            }
        }
    }
}

impl std::error::Error for KeyError {}

/// Check length and alphabet. Shared by [`Key`] and action names.
pub(crate) fn check(text: &str, allowed: impl Fn(u8) -> bool) -> Result<(), KeyError> {
    if text.is_empty() {
        return Err(KeyError::Empty);
    }
    if text.len() > MAX_KEY_LEN {
        return Err(KeyError::TooLong(text.len()));
    }
    text.bytes()
        .position(|b| !allowed(b))
        .map_or(Ok(()), |at| Err(KeyError::BadByte(at)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_alphabet() {
        assert_eq!(Key::new("a-1").map(|k| k.to_string()), Ok("a-1".to_owned()));
    }

    #[test]
    fn refuses_empty_long_and_foreign_bytes() {
        assert_eq!(Key::new(""), Err(KeyError::Empty));
        assert_eq!(Key::new("a".repeat(65)), Err(KeyError::TooLong(65)));
        assert_eq!(Key::new("a".repeat(64)).map(|k| k.as_str().len()), Ok(64));
        assert_eq!(Key::new("ab c"), Err(KeyError::BadByte(2)));
        assert_eq!(Key::new("A"), Err(KeyError::BadByte(0)));
        assert_eq!(Key::new("a\"b"), Err(KeyError::BadByte(1)));
    }

    #[test]
    fn every_byte_outside_the_alphabet_is_refused() {
        for b in 0..=u8::MAX {
            let ok = b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
            let text = String::from_utf8_lossy(&[b]).into_owned();
            assert_eq!(Key::new(text).is_ok(), ok, "byte {b}");
        }
    }
}
