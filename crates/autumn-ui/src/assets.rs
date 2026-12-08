//! Asset URLs as data.
//!
//! Markup names each file by its served path, such as `"/static/css/app.css"`,
//! and asks an [`AssetUrls`] for the URL to put in the page. autumn-web
//! answers with a content-hashed URL that a browser may cache for a year. A
//! preview answers with the bare path, so an edit shows on reload.
//!
//! The path stays a literal in the markup, so a reader sees which file a tag
//! loads, and a test can check that the file exists.

/// Turns a served asset path into the URL a page links.
pub trait AssetUrls {
    /// The URL for `path`, a served path such as `"/static/css/app.css"`.
    fn url(&self, path: &'static str) -> String;
}

/// Each asset at its bare path, with no content hash.
///
/// For previews and tests. A page served this way revalidates each asset on
/// every load, which is right for a preview and wrong for production.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unhashed;

impl AssetUrls for Unhashed {
    fn url(&self, path: &'static str) -> String {
        path.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unhashed_returns_the_path_itself() {
        assert_eq!(Unhashed.url("/static/css/app.css"), "/static/css/app.css");
    }
}
