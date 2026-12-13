//! Accessibility rules that markup shares.

/// Whether `text` shows nothing: only white space and zero-width characters.
///
/// Such a text gives no accessible name, and the name check of every
/// primitive rejects it. Use this to give a name from data a fallback:
///
/// ```rust
/// use autumn_ui::a11y::is_blank;
///
/// let title = "\u{200B}".to_owned();
/// let label = if is_blank(&title) { "Untitled".to_owned() } else { title };
/// assert_eq!(label, "Untitled");
/// ```
#[must_use]
pub fn is_blank(text: &str) -> bool {
    text.chars().all(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'
            )
    })
}

/// The `type` of a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonType {
    /// `type="button"`: an inert button driven by JavaScript or htmx.
    #[default]
    Button,
    /// `type="submit"`: submits the enclosing form.
    Submit,
    /// `type="reset"`: resets the enclosing form.
    Reset,
}

impl ButtonType {
    /// The value of the `type` attribute.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Button => "button",
            Self::Submit => "submit",
            Self::Reset => "reset",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ButtonType, is_blank};

    #[test]
    fn button_type_is_the_attribute_value() {
        assert_eq!(ButtonType::default().as_str(), "button");
        assert_eq!(ButtonType::Submit.as_str(), "submit");
        assert_eq!(ButtonType::Reset.as_str(), "reset");
    }

    #[test]
    fn blank_is_white_space_and_zero_width_only() {
        for text in ["", " ", "\t\n", "\u{200B}", " \u{FEFF}\u{2060} "] {
            assert!(is_blank(text), "{text:?}");
        }
        for text in ["a", " a ", "\u{200B}x", "0"] {
            assert!(!is_blank(text), "{text:?}");
        }
    }
}
