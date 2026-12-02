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

#[cfg(test)]
mod tests {
    use super::is_blank;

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
