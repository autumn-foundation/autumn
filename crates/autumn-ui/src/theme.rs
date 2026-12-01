//! Theme preference and density words (issue #3396).
//!
//! The design tokens follow the OS color scheme. A user can override it. A
//! layout reads [`Theme`] from the `autumn.theme` cookie and renders
//! `data-theme` on `<html>`, so the first paint shows the right theme.
//! [`crate::Document::theme`] and [`crate::Document::density`] set both.
//!
//! ```
//! use autumn_ui::theme::{Density, Theme};
//!
//! let theme = Theme::parse("dark").unwrap_or_default();
//! assert_eq!(theme.data_theme(), Some("dark"));
//! assert_eq!(Theme::System.data_theme(), None);
//! assert_eq!(Theme::from_cookie_header("a=1; autumn.theme=light"), Theme::Light);
//! assert_eq!(Density::Compact.as_str(), "compact");
//! ```
//!
//! With the `axum` feature (autumn-web turns it on), [`Theme`] is a request
//! extractor and has `Theme::from_headers`. A shared page cache must vary on
//! `Cookie` when the layout reads the theme.

/// Name of the theme preference cookie.
pub const THEME_COOKIE: &str = "autumn.theme";

/// Path of autumn-web's theme route (`autumn_web::ui::theme::router`), and the
/// default form action of its theme toggle widget.
pub const THEME_PATH: &str = "/_autumn/theme";

/// Lifetime of the theme cookie: one year.
pub const THEME_COOKIE_MAX_AGE_SECS: u64 = 365 * 24 * 60 * 60;

/// A user's color scheme preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Theme {
    /// Follow the OS setting. No `data-theme` attribute.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

impl Theme {
    /// All values, in toggle order.
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// The cookie and form word: `"system"`, `"light"` or `"dark"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// Parse a word from [`Theme::as_str`]. Any other text gives `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|theme| theme.as_str() == value)
    }

    /// The value for the `data-theme` attribute, or `None` for
    /// [`Theme::System`] (omit the attribute).
    #[must_use]
    pub const fn data_theme(self) -> Option<&'static str> {
        match self {
            Self::System => None,
            Self::Light | Self::Dark => Some(self.as_str()),
        }
    }

    /// Read the preference from the values of one or more `Cookie` headers.
    ///
    /// The first valid `autumn.theme` value wins. The value is no secret, so
    /// a second copy (for example with a `Domain=`) must not lock the user on
    /// one theme. No valid value gives [`Theme::System`].
    #[must_use]
    pub fn from_cookie_headers<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        values
            .into_iter()
            .flat_map(|value| value.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .filter(|(name, _)| name.trim() == THEME_COOKIE)
            .find_map(|(_, value)| Self::parse(value.trim()))
            .unwrap_or_default()
    }

    /// Read the preference from one `Cookie` header value.
    #[must_use]
    pub fn from_cookie_header(value: &str) -> Self {
        Self::from_cookie_headers([value])
    }

    /// Read the preference from the `Cookie` headers of a request.
    #[cfg(feature = "axum")]
    #[must_use]
    pub fn from_headers(headers: &http::HeaderMap) -> Self {
        Self::from_cookie_headers(
            headers
                .get_all(http::header::COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok()),
        )
    }

    /// A `Set-Cookie` value that stores this preference.
    ///
    /// [`Theme::System`] expires the cookie. The cookie is not `HttpOnly`,
    /// because `autumn-widgets.js` writes it too. It is not `Secure`: it
    /// holds no secret, and the no-JS path must also work on plain http
    /// (a dev server on a LAN address).
    #[must_use]
    pub fn set_cookie(self) -> String {
        match self {
            Self::System => format!("{THEME_COOKIE}=; Path=/; Max-Age=0; SameSite=Lax"),
            Self::Light | Self::Dark => format!(
                "{THEME_COOKIE}={}; Path=/; Max-Age={THEME_COOKIE_MAX_AGE_SECS}; SameSite=Lax",
                self.as_str()
            ),
        }
    }
}

impl std::fmt::Display for Theme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error for a word that is not `system`, `light` or `dark`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownTheme;

impl std::fmt::Display for UnknownTheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unknown theme: use system, light or dark")
    }
}

impl std::error::Error for UnknownTheme {}

impl std::str::FromStr for Theme {
    type Err = UnknownTheme;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value).ok_or(UnknownTheme)
    }
}

#[cfg(feature = "axum")]
impl<S> axum_core::extract::FromRequestParts<S> for Theme
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self::from_headers(&parts.headers))
    }
}

/// Spacing density. Set it with `data-density` on any element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Density {
    /// Space tokens at 0.75×.
    Compact,
    /// Space tokens at 1× (the default).
    #[default]
    Comfortable,
    /// Space tokens at 1.25×.
    Spacious,
}

impl Density {
    /// All values, from small to large.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Comfortable, Self::Spacious];

    /// The `data-density` attribute value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Comfortable => "comfortable",
            Self::Spacious => "spacious",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_the_three_words_only() {
        assert_eq!(Theme::parse("system"), Some(Theme::System));
        assert_eq!(Theme::parse("light"), Some(Theme::Light));
        assert_eq!(Theme::parse("dark"), Some(Theme::Dark));
        for bad in ["", "Dark", " dark", "blue", "dark\"><script>"] {
            assert_eq!(Theme::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn as_str_round_trips_and_system_is_the_default() {
        assert_eq!(Theme::default(), Theme::System);
        assert_eq!(Theme::ALL, [Theme::System, Theme::Light, Theme::Dark]);
        for theme in Theme::ALL {
            assert_eq!(Theme::parse(theme.as_str()), Some(theme));
        }
    }

    #[test]
    fn data_theme_is_none_for_system() {
        assert_eq!(Theme::System.data_theme(), None);
        assert_eq!(Theme::Light.data_theme(), Some("light"));
        assert_eq!(Theme::Dark.data_theme(), Some("dark"));
    }

    #[test]
    fn cookie_header_reads_the_theme() {
        assert_eq!(Theme::from_cookie_headers([]), Theme::System);
        assert_eq!(
            Theme::from_cookie_header("a=1; autumn.theme=dark"),
            Theme::Dark
        );
        assert_eq!(
            Theme::from_cookie_header("autumn.theme=purple"),
            Theme::System
        );
    }

    /// A theme is no secret, so a second cookie (for example a `Domain=`
    /// copy) must not lock the user on System. The first valid value wins.
    #[test]
    fn cookie_header_takes_the_first_valid_value() {
        assert_eq!(
            Theme::from_cookie_header("autumn.theme=dark; autumn.theme=light"),
            Theme::Dark
        );
        assert_eq!(
            Theme::from_cookie_header("autumn.theme=bad; autumn.theme=light"),
            Theme::Light
        );
        assert_eq!(
            Theme::from_cookie_headers(["autumn.theme=bad", "autumn.theme=dark"]),
            Theme::Dark
        );
    }

    #[test]
    fn from_str_and_display_use_the_cookie_words() {
        for theme in Theme::ALL {
            assert_eq!(theme.to_string(), theme.as_str());
            assert_eq!(theme.as_str().parse::<Theme>(), Ok(theme));
        }
        assert!("Dark".parse::<Theme>().is_err());
        assert_eq!(
            UnknownTheme.to_string(),
            "unknown theme: use system, light or dark"
        );
    }

    #[test]
    fn set_cookie_stores_light_and_dark_for_a_year() {
        let cookie = Theme::Dark.set_cookie();
        assert_eq!(
            cookie,
            "autumn.theme=dark; Path=/; Max-Age=31536000; SameSite=Lax"
        );
        // The widget script writes this cookie, so it must not be HttpOnly.
        // No `Secure`: the value is no secret, and a dev server on plain
        // http (a LAN address) must keep the no-JS path working.
        assert!(!cookie.contains("HttpOnly") && !cookie.contains("Secure"));
    }

    #[test]
    fn set_cookie_for_system_expires_the_cookie() {
        assert_eq!(
            Theme::System.set_cookie(),
            "autumn.theme=; Path=/; Max-Age=0; SameSite=Lax"
        );
    }

    #[test]
    fn density_words_match_the_stylesheet() {
        assert_eq!(Density::default(), Density::Comfortable);
        let words: Vec<_> = Density::ALL.iter().map(|d| d.as_str()).collect();
        assert_eq!(words, ["compact", "comfortable", "spacious"]);
        for word in words {
            let rule = format!("[data-density=\"{word}\"]");
            assert!(crate::tokens::TOKENS_CSS.contains(&rule), "{rule}");
        }
    }

    #[cfg(feature = "axum")]
    #[test]
    fn from_headers_reads_every_cookie_header() {
        let mut headers = http::HeaderMap::new();
        headers.append(
            http::header::COOKIE,
            http::HeaderValue::from_static("autumn.theme=bad"),
        );
        headers.append(
            http::header::COOKIE,
            http::HeaderValue::from_static("autumn.theme=light"),
        );
        assert_eq!(Theme::from_headers(&headers), Theme::Light);
        assert_eq!(Theme::from_headers(&http::HeaderMap::new()), Theme::System);
    }
}
