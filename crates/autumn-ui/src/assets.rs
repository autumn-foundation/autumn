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

/// The first line of [`AssetMap::to_text`]. It names the format and its
/// version, so a reader refuses text from another format.
pub const ASSET_MAP_HEADER: &str = "autumn-asset-map 1";

/// Served asset paths and the URLs an origin gives them, as data.
///
/// An edge capsule has no manifest and no hash function. `autumn build` asks
/// the origin binary for this map and bakes it into the capsule, so both lanes
/// link the same URL for each asset. A path that is not in the map gets its
/// bare path, as the origin gives a path it does not fingerprint.
///
/// ```
/// use autumn_ui::assets::{AssetMap, AssetUrls};
///
/// let mut map = AssetMap::new();
/// map.insert("/static/js/htmx.min.js", "/static/js/htmx.min.0a1b2c3d.js").unwrap();
/// let text = map.to_text();
/// let again = AssetMap::parse(&text).unwrap();
/// assert_eq!(again, map);
/// assert_eq!(again.url("/static/js/htmx.min.js"), "/static/js/htmx.min.0a1b2c3d.js");
/// assert_eq!(again.url("/static/css/app.css"), "/static/css/app.css");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssetMap {
    /// Sorted by path, with each path once.
    entries: Vec<(String, String)>,
}

/// Why a path, a URL or a map text is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetMapError {
    /// The text does not start with [`ASSET_MAP_HEADER`].
    Header,
    /// A path does not start with `/`, or a path or URL holds a tab, a line
    /// end or nothing.
    Entry(String),
    /// A line of the text has no tab between the path and the URL.
    Line(usize),
    /// The text gives one path two times.
    Duplicate(String),
}

impl std::fmt::Display for AssetMapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Header => write!(f, "an asset map starts with `{ASSET_MAP_HEADER}`"),
            Self::Entry(entry) => write!(
                f,
                "asset map entry `{}` is not a served path or URL",
                entry.escape_debug()
            ),
            Self::Line(line) => write!(f, "asset map line {line} has no tab"),
            Self::Duplicate(path) => write!(f, "asset map gives `{path}` two times"),
        }
    }
}

impl std::error::Error for AssetMapError {}

/// `true` when `text` can go in one field of a map line.
fn field_ok(text: &str) -> bool {
    !text.is_empty() && !text.contains(['\t', '\n', '\r'])
}

impl AssetMap {
    /// An empty map: every asset at its bare path.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Give `path` the URL `url`. A second insert of a path replaces its URL.
    ///
    /// # Errors
    ///
    /// [`AssetMapError::Entry`] when `path` does not start with `/`, or when
    /// `path` or `url` is empty or holds a tab or a line end.
    pub fn insert(
        &mut self,
        path: impl Into<String>,
        url: impl Into<String>,
    ) -> Result<(), AssetMapError> {
        let (path, url) = (path.into(), url.into());
        if !path.starts_with('/') || !field_ok(&path) {
            return Err(AssetMapError::Entry(path));
        }
        if !field_ok(&url) {
            return Err(AssetMapError::Entry(url));
        }
        match self
            .entries
            .binary_search_by(|(p, _)| p.as_str().cmp(&path))
        {
            Ok(at) => {
                if let Some(entry) = self.entries.get_mut(at) {
                    entry.1 = url;
                }
            }
            Err(at) => self.entries.insert(at, (path, url)),
        }
        Ok(())
    }

    /// The URL of `path`, when the map gives one.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&str> {
        self.entries
            .binary_search_by(|(p, _)| p.as_str().cmp(path))
            .ok()
            .and_then(|at| self.entries.get(at))
            .map(|(_, url)| url.as_str())
    }

    /// The number of paths in the map.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` when the map gives no path a URL.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Each path and its URL, sorted by path.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(p, u)| (p.as_str(), u.as_str()))
    }

    /// The map as text: [`ASSET_MAP_HEADER`], then one `path<TAB>url` line
    /// per path, sorted. The same map always gives the same bytes.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut text = String::from(ASSET_MAP_HEADER);
        text.push('\n');
        for (path, url) in &self.entries {
            text.push_str(path);
            text.push('\t');
            text.push_str(url);
            text.push('\n');
        }
        text
    }

    /// Read text from [`AssetMap::to_text`]. Blank lines and CRLF line ends
    /// are accepted.
    ///
    /// # Errors
    ///
    /// An [`AssetMapError`] when the header is not the first line, a line has
    /// no tab, an entry is refused by [`AssetMap::insert`], or a path comes
    /// two times.
    pub fn parse(text: &str) -> Result<Self, AssetMapError> {
        let mut lines = text.lines().map(|line| line.trim_end_matches('\r'));
        if lines.next() != Some(ASSET_MAP_HEADER) {
            return Err(AssetMapError::Header);
        }
        let mut map = Self::new();
        for (index, line) in lines.enumerate() {
            if line.is_empty() {
                continue;
            }
            let (path, url) = line
                .split_once('\t')
                .ok_or_else(|| AssetMapError::Line(index.saturating_add(2)))?;
            if map.get(path).is_some() {
                return Err(AssetMapError::Duplicate(path.to_owned()));
            }
            map.insert(path, url)?;
        }
        Ok(map)
    }
}

impl AssetUrls for AssetMap {
    fn url(&self, path: &'static str) -> String {
        self.get(path).unwrap_or(path).to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> AssetMap {
        let mut map = AssetMap::new();
        map.insert("/static/js/htmx.min.js", "/static/js/htmx.min.11111111.js")
            .unwrap();
        map.insert("/static/css/app.css", "/static/css/app.22222222.css")
            .unwrap();
        map
    }

    #[test]
    fn a_mapped_path_gets_its_url_and_another_path_stays_bare() {
        let map = map();
        assert_eq!(
            map.url("/static/css/app.css"),
            "/static/css/app.22222222.css"
        );
        assert_eq!(map.url("/static/img/logo.png"), "/static/img/logo.png");
        assert_eq!(map.len(), 2);
        assert!(!map.is_empty());
        assert!(AssetMap::new().is_empty());
    }

    #[test]
    fn text_is_sorted_and_round_trips() {
        let text = map().to_text();
        assert_eq!(
            text,
            "autumn-asset-map 1\n\
             /static/css/app.css\t/static/css/app.22222222.css\n\
             /static/js/htmx.min.js\t/static/js/htmx.min.11111111.js\n"
        );
        assert_eq!(AssetMap::parse(&text).unwrap(), map());
        assert_eq!(AssetMap::parse(&text.replace('\n', "\r\n")).unwrap(), map());
    }

    #[test]
    fn an_empty_map_is_the_header_alone() {
        assert_eq!(AssetMap::new().to_text(), "autumn-asset-map 1\n");
        assert_eq!(
            AssetMap::parse("autumn-asset-map 1\n").unwrap(),
            AssetMap::new()
        );
    }

    #[test]
    fn a_second_insert_replaces_the_url() {
        let mut map = map();
        map.insert("/static/css/app.css", "/static/css/app.33333333.css")
            .unwrap();
        assert_eq!(
            map.get("/static/css/app.css"),
            Some("/static/css/app.33333333.css")
        );
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn bad_entries_are_refused() {
        let mut map = AssetMap::new();
        for (path, url) in [
            ("static/x.css", "/x"),
            ("", "/x"),
            ("/x\ty", "/x"),
            ("/x", ""),
            ("/x", "/x\ny"),
        ] {
            assert!(
                matches!(map.insert(path, url), Err(AssetMapError::Entry(_))),
                "{path:?} {url:?}"
            );
        }
        assert!(map.is_empty());
    }

    #[test]
    fn bad_text_is_refused() {
        assert_eq!(AssetMap::parse(""), Err(AssetMapError::Header));
        assert_eq!(
            AssetMap::parse("autumn-asset-map 2\n"),
            Err(AssetMapError::Header)
        );
        assert_eq!(
            AssetMap::parse("autumn-asset-map 1\n/a\t/b\n/c /d\n"),
            Err(AssetMapError::Line(3))
        );
        assert_eq!(
            AssetMap::parse("autumn-asset-map 1\n/a\t/b\n/a\t/c\n"),
            Err(AssetMapError::Duplicate("/a".to_owned()))
        );
        assert!(matches!(
            AssetMap::parse("autumn-asset-map 1\nrel\t/b\n"),
            Err(AssetMapError::Entry(_))
        ));
        assert!(AssetMapError::Line(3).to_string().contains("line 3"));
    }

    #[test]
    fn unhashed_returns_the_path_itself() {
        assert_eq!(Unhashed.url("/static/css/app.css"), "/static/css/app.css");
    }
}
