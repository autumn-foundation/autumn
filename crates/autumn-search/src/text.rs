//! Tokenization shared by the search backends.
//!
//! Defined once so every backend agrees on where a word starts and ends. The
//! in-memory backend and the hashing embedder rank on [`tokenize`]'s output.
//! The Postgres backend gives `tsvector` the same words through
//! [`spaced_words`], and the index's dictionary then folds and stems them.

/// The runs of alphanumeric characters in `text`, unchanged.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// The words of `text`, joined by single spaces, for an engine that has its
/// own parser.
///
/// Postgres' default parser keeps an email, a host name, a path, a URL or a
/// version string as one token, so a word inside one cannot be found. With
/// only spaces between words it has none of those to recognize.
///
/// Case is kept: the engine's dictionary does the folding.
pub fn spaced_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in words(text) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Split `text` into lowercase alphanumeric tokens.
///
/// Unicode-aware (so `Äpfel` and `äpfel` yield the same token) and free of
/// punctuation, which is what makes an operator-looking query like `rust*` or
/// `title:rust` decompose into ordinary terms rather than query syntax.
pub fn tokenize(text: &str) -> impl Iterator<Item = String> + '_ {
    words(text).map(str::to_lowercase)
}

/// Tokenize a user query, returning `None` when nothing usable remains.
///
/// The caller MUST treat `None` as an empty result set and issue **no** query
/// — never an unfiltered scan. This mirrors the fail-closed contract of
/// `autumn_web::repository::sqlite_fts5_match_query`.
#[must_use]
pub fn query_tokens(query: &str) -> Option<Vec<String>> {
    let tokens: Vec<String> = tokenize(query).collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(text: &str) -> Vec<String> {
        tokenize(text).collect()
    }

    #[test]
    fn tokenizing_lowercases_and_drops_punctuation() {
        assert_eq!(
            tokens("Rust web frameworks!"),
            ["rust", "web", "frameworks"]
        );
    }

    #[test]
    fn operator_syntax_decomposes_into_plain_terms() {
        assert_eq!(tokens("title:rust"), ["title", "rust"]);
        assert_eq!(tokens("rust*"), ["rust"]);
        assert_eq!(
            tokens("\"; DROP TABLE users; --"),
            ["drop", "table", "users"]
        );
    }

    #[test]
    fn tokenizing_is_unicode_case_folding() {
        assert_eq!(tokens("Äpfel"), ["äpfel"]);
        assert_eq!(tokens("äpfel"), ["äpfel"]);
    }

    #[test]
    fn spaced_words_leaves_no_compound_token_for_an_engine_parser() {
        assert_eq!(spaced_words("support@example.com"), "support example com");
        assert_eq!(spaced_words("  /usr/local/bin "), "usr local bin");
        assert_eq!(spaced_words("Cargo.toml v1.4.2"), "Cargo toml v1 4 2");
        assert_eq!(spaced_words("-- ;"), "");
    }

    #[test]
    fn spaced_words_splits_where_tokenize_does() {
        for text in ["https://autumn.dev/guide?q=1", "snake_case", "Äpfel, x²"] {
            assert_eq!(tokens(&spaced_words(text)), tokens(text));
        }
    }

    #[test]
    fn a_blank_query_yields_none_so_callers_fail_closed() {
        assert!(query_tokens("").is_none());
        assert!(query_tokens("   ").is_none());
        assert!(query_tokens("\t\n").is_none());
        assert!(query_tokens("-- ;").is_none());
        assert_eq!(
            query_tokens("rust").as_deref(),
            Some(["rust".to_owned()].as_slice())
        );
    }
}
