//! The HTML document shell: `<html>`, `<head>` and `<body>`.
//!
//! [`Document`] writes no inline script or style, so a page passes a
//! `script-src 'self'; style-src 'self'` Content-Security-Policy. Stylesheets
//! and scripts appear in the order the calls add them. Each asset URL comes
//! from the [`AssetUrls`] given to [`Document::render`].

use maud::{DOCTYPE, Markup, html};

use crate::assets::AssetUrls;
use crate::theme::{Density, Theme};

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
    csrf_token: Option<String>,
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
            csrf_token: None,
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

    /// Render `<meta name="csrf-token">`, which autumn's htmx CSRF helper
    /// reads.
    #[must_use]
    pub fn csrf_token(mut self, token: impl Into<String>) -> Self {
        self.csrf_token = Some(token.into());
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
                    @if let Some(token) = &self.csrf_token {
                        meta name="csrf-token" content=(token);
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
                    (self.head)
                }
                body { (self.body) }
            }
        }
    }
}
