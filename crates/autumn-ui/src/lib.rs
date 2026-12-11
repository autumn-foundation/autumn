//! Markup, design tokens and theme for Autumn apps.
//!
//! This crate holds what a designer iterates on: the design tokens, the theme
//! and density words, the HTML document shell, and the fixture catalogue that
//! shows each layout and state from mock data. It depends on `maud` only, so
//! an app's UI crate that depends on it rebuilds in seconds. autumn-web
//! re-exports it, so the same functions render the preview and production.
//!
//! Rules, held by `tests/boundary.rs`:
//!
//! - The default build depends on `maud` and nothing else.
//! - `src/` reads no file, network, environment or clock, and has no
//!   `async fn` other than the optional `Theme` extractor. The one exception
//!   is the `preview` module, the local server, behind the `preview`
//!   feature.
//! - Markup names each asset by its served path and asks an [`AssetUrls`]
//!   for the URL. autumn-web answers with a hashed URL; a preview answers
//!   with the bare path.
//!
//! Start with [`Document`] and
//! [`Catalogue`](fixture::Catalogue).

// Production code in this crate has no `unwrap()`. Keep it at zero.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod a11y;
pub mod assets;
#[cfg(feature = "maud")]
pub mod check;
pub mod csrf;
#[cfg(feature = "maud")]
pub mod document;
#[cfg(feature = "maud")]
pub mod error_page;
#[cfg(feature = "maud")]
pub mod fixture;
#[cfg(feature = "maud")]
pub mod links;
#[cfg(feature = "preview")]
pub mod preview;
pub mod scripts;
pub mod theme;
pub mod tokens;
pub mod widgets;
pub mod widgets_css;

pub use assets::{AssetMap, AssetUrls, Unhashed};
#[cfg(feature = "maud")]
pub use document::Document;

/// Join `&'static str` constants into one `&'static str` at compile time.
///
/// `concat!` takes literals only. This takes any `const` text, such as
/// [`tokens::TOKENS_CSS`], so a stylesheet can bundle the tokens with its own
/// rules and stay a `const`.
///
/// ```
/// use autumn_ui::tokens::TOKENS_CSS;
///
/// const APP_CSS: &str = autumn_ui::concat_const!(TOKENS_CSS, "\nbody { color: var(--text); }");
/// assert!(APP_CSS.starts_with(TOKENS_CSS));
/// assert!(APP_CSS.ends_with("var(--text); }"));
/// ```
#[macro_export]
macro_rules! concat_const {
    ($($part:expr),+ $(,)?) => {{
        const PARTS: &[&str] = &[$($part),+];
        const LEN: usize = $crate::__concat_len(PARTS);
        const BYTES: [u8; LEN] = $crate::__concat_bytes::<LEN>(PARTS);
        // Each part is UTF-8, so the join is too; `match` keeps it `const`.
        match ::core::str::from_utf8(&BYTES) {
            Ok(text) => text,
            Err(_) => "",
        }
    }};
}

#[doc(hidden)]
#[must_use]
pub const fn __concat_len(parts: &[&str]) -> usize {
    let mut len = 0;
    let mut i = 0;
    while i < parts.len() {
        len += parts[i].len();
        i += 1;
    }
    len
}

#[doc(hidden)]
#[must_use]
pub const fn __concat_bytes<const N: usize>(parts: &[&str]) -> [u8; N] {
    let mut out = [0u8; N];
    let mut at = 0;
    let mut i = 0;
    while i < parts.len() {
        let bytes = parts[i].as_bytes();
        let mut j = 0;
        while j < bytes.len() && at < N {
            out[at] = bytes[j];
            at += 1;
            j += 1;
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod concat_tests {
    const JOINED: &str = crate::concat_const!("a", crate::tokens::FLASH_CSS, "é");

    #[test]
    fn concat_const_joins_in_order() {
        assert_eq!(JOINED, format!("a{}é", crate::tokens::FLASH_CSS));
        assert_eq!(crate::concat_const!("x"), "x");
        assert_eq!(crate::concat_const!("", ""), "");
    }

    /// The helpers also run at run time, so a const-only bug cannot hide.
    #[test]
    fn helpers_join_at_run_time() {
        let parts: &[&str] = &["ab", "", "cé"];
        let len = std::hint::black_box(crate::__concat_len)(parts);
        assert_eq!(len, 5);
        let bytes = std::hint::black_box(crate::__concat_bytes::<5>)(parts);
        assert_eq!(&bytes, "abcé".as_bytes());
        // A short buffer keeps the first bytes and does not panic.
        let short = std::hint::black_box(crate::__concat_bytes::<2>)(parts);
        assert_eq!(&short, b"ab");
    }
}
