//! The HTML document shell: `<html>`, `<head>` and `<body>`.
//!
//! [`Document`] writes no inline script or style, so a page passes a
//! `script-src 'self'; style-src 'self'` Content-Security-Policy. Stylesheets
//! and scripts appear in the order the calls add them. Each asset URL comes
//! from the [`AssetUrls`] given to [`Document::render`].

use maud::{DOCTYPE, Markup, html};

use crate::assets::AssetUrls;
use crate::scripts::{CSRF_JS_PATH, THEME_JS_PATH};
use crate::theme::{Density, Theme};

/// Where the `csrf-token` meta tag gets its token.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CsrfMeta {
    /// No meta tag.
    None,
    /// The token the server gave.
    Token(String),
    /// An empty tag that `autumn-csrf.js` fills from the origin.
    FromOrigin,
}

/// How a `<script>` loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Load {
    /// Blocks parsing, in document order.
    Blocking,
    /// Runs after parsing, in document order.
    Deferred,
}

/// An HTML document, built with calls and rendered once.
///
/// ```
/// use autumn_ui::{Document, Unhashed};
///
/// let html = Document::new("Contacts", maud::html! { main { "…" } })
///     .stylesheet("/static/css/app.css")
///     .script("/static/js/htmx.min.js")
///     .deferred_script("/static/js/app.js")
///     .csrf_token("token")
///     .render(&Unhashed)
///     .into_string();
/// assert!(html.contains(r#"<meta name="csrf-token" content="token">"#));
/// ```
#[derive(Debug, Clone)]
pub struct Document {
    title: String,
    lang: String,
    theme: Theme,
    density: Density,
    theme_from_cookie: bool,
    csrf: CsrfMeta,
    stylesheets: Vec<&'static str>,
    scripts: Vec<(&'static str, Load)>,
    head: Markup,
    body: Markup,
}

impl Document {
    /// A document with this title and body, in English, with no assets.
    #[must_use]
    pub fn new(title: impl Into<String>, body: Markup) -> Self {
        Self {
            title: title.into(),
            lang: "en".to_owned(),
            theme: Theme::System,
            density: Density::Comfortable,
            theme_from_cookie: false,
            csrf: CsrfMeta::None,
            stylesheets: Vec::new(),
            scripts: Vec::new(),
            head: html! {},
            body,
        }
    }

    /// The `lang` attribute of `<html>`.
    #[must_use]
    pub fn lang(mut self, lang: impl Into<String>) -> Self {
        self.lang = lang.into();
        self
    }

    /// Render `data-theme` for [`Theme::Light`] and [`Theme::Dark`].
    #[must_use]
    pub const fn theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// Render `data-density` for any density but [`Density::Comfortable`].
    #[must_use]
    pub const fn density(mut self, density: Density) -> Self {
        self.density = density;
        self
    }

    /// Apply the `autumn.theme` cookie in the browser, before the first
    /// paint.
    ///
    /// Use it on a page whose server cannot read the cookie, such as an edge
    /// route. It links [`crate::scripts::THEME_JS`] as the first script in
    /// `<head>`, blocking. A theme set with [`Document::theme`] stays.
    ///
    /// ```
    /// use autumn_ui::{Document, Unhashed};
    ///
    /// let html = Document::new("Home", maud::html! {})
    ///     .theme_from_cookie()
    ///     .render(&Unhashed)
    ///     .into_string();
    /// assert!(html.contains(r#"<script src="/static/js/autumn-theme.js"></script>"#));
    /// ```
    #[must_use]
    pub const fn theme_from_cookie(mut self) -> Self {
        self.theme_from_cookie = true;
        self
    }

    /// Render `<meta name="csrf-token">`, which autumn's htmx CSRF helper
    /// reads.
    #[must_use]
    pub fn csrf_token(mut self, token: impl Into<String>) -> Self {
        self.csrf = CsrfMeta::Token(token.into());
        self
    }

    /// Get the CSRF token from the origin in the browser.
    ///
    /// Use it on a page whose server has no request token, such as an edge
    /// route. It renders an empty `<meta name="csrf-token">` and links
    /// [`crate::scripts::CSRF_JS`] with `defer`, after the other scripts. The
    /// script fills the tag and each
    /// [`crate::csrf::csrf_input_from_origin`] input. It replaces
    /// [`Document::csrf_token`].
    ///
    /// ```
    /// use autumn_ui::{Document, Unhashed};
    ///
    /// let html = Document::new("Home", maud::html! {})
    ///     .csrf_from_origin()
    ///     .render(&Unhashed)
    ///     .into_string();
    /// assert!(html.contains(r#"<meta name="csrf-token" content="" data-autumn-csrf>"#));
    /// assert!(html.contains(r#"<script src="/static/js/autumn-csrf.js" defer></script>"#));
    /// ```
    #[must_use]
    pub fn csrf_from_origin(mut self) -> Self {
        self.csrf = CsrfMeta::FromOrigin;
        self
    }

    /// Link a stylesheet by its served path.
    #[must_use]
    pub fn stylesheet(mut self, path: &'static str) -> Self {
        self.stylesheets.push(path);
        self
    }

    /// The served paths of the linked stylesheets, in link order.
    #[must_use]
    pub fn stylesheets(&self) -> &[&'static str] {
        &self.stylesheets
    }

    /// Load a script by its served path. It blocks parsing.
    #[must_use]
    pub fn script(mut self, path: &'static str) -> Self {
        self.scripts.push((path, Load::Blocking));
        self
    }

    /// Load a script with `defer`.
    #[must_use]
    pub fn deferred_script(mut self, path: &'static str) -> Self {
        self.scripts.push((path, Load::Deferred));
        self
    }

    /// Extra markup at the end of `<head>`, such as `<meta>` tags.
    #[must_use]
    pub fn head(mut self, head: Markup) -> Self {
        self.head = head;
        self
    }

    /// The document as markup.
    #[must_use]
    pub fn render(&self, assets: &dyn AssetUrls) -> Markup {
        let density = (self.density != Density::Comfortable).then(|| self.density.as_str());
        html! {
            (DOCTYPE)
            html lang=(self.lang) data-theme=[self.theme.data_theme()] data-density=[density] {
                head {
                    meta charset="utf-8";
                    meta name="viewport" content="width=device-width, initial-scale=1";
                    title { (self.title) }
                    @if self.theme_from_cookie {
                        script src=(assets.url(THEME_JS_PATH)) {}
                    }
                    @match &self.csrf {
                        CsrfMeta::None => {}
                        CsrfMeta::Token(token) => meta name="csrf-token" content=(token);,
                        CsrfMeta::FromOrigin => meta name="csrf-token" content="" data-autumn-csrf;,
                    }
                    @for path in &self.stylesheets {
                        link rel="stylesheet" href=(assets.url(path));
                    }
                    @for (path, load) in &self.scripts {
                        @match load {
                            Load::Blocking => script src=(assets.url(path)) {},
                            Load::Deferred => script src=(assets.url(path)) defer {},
                        }
                    }
                    @if self.csrf == CsrfMeta::FromOrigin {
                        script src=(assets.url(CSRF_JS_PATH)) defer {}
                    }
                    (self.head)
                }
                body { (self.body) }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Document;
    use crate::Unhashed;

    #[test]
    fn the_theme_script_comes_first_and_the_csrf_script_last() {
        let html = Document::new("t", maud::html! {})
            .stylesheet("/static/css/app.css")
            .deferred_script("/static/js/app.js")
            .csrf_from_origin()
            .theme_from_cookie()
            .render(&Unhashed)
            .into_string();
        let at = |needle: &str| html.find(needle).unwrap_or_else(|| panic!("{needle}"));
        assert!(at("autumn-theme.js") < at("app.css"));
        assert!(at("app.js") < at("autumn-csrf.js"));
        assert_eq!(html.matches("csrf-token").count(), 1);
    }

    #[test]
    fn the_last_csrf_call_wins() {
        let from_origin = Document::new("t", maud::html! {})
            .csrf_token("abc")
            .csrf_from_origin()
            .render(&Unhashed)
            .into_string();
        assert!(!from_origin.contains("abc"));
        let token = Document::new("t", maud::html! {})
            .csrf_from_origin()
            .csrf_token("abc")
            .render(&Unhashed)
            .into_string();
        assert!(token.contains(r#"content="abc""#));
        assert!(!token.contains("autumn-csrf.js"));
        assert!(!token.contains("data-autumn-csrf"));
    }

    #[test]
    fn a_plain_document_links_neither_script() {
        let html = Document::new("t", maud::html! {})
            .render(&Unhashed)
            .into_string();
        assert!(!html.contains("autumn-theme.js"));
        assert!(!html.contains("autumn-csrf.js"));
    }
}
