//! A catalogue of fixtures and mock routes, for a preview with no backend.
//!
//! A [`Fixture`] renders one layout, component or state from hand-built data.
//! It makes the same calls a handler makes, with a view model built by hand.
//! So a state that is hard to reach in the app (an empty list, a redacted
//! field, a read-only viewer) is one fixture.
//!
//! A [`Mock`] answers an htmx request (`hx-get`, `hx-post` and the rest) with
//! a fragment, so the preview is interactive without a server.
//!
//! ```
//! use autumn_ui::fixture::{Catalogue, Fixture, Method, MockRequest};
//! use autumn_ui::{AssetUrls, Unhashed};
//! use maud::{Markup, html};
//!
//! fn card(_: &dyn AssetUrls) -> Markup {
//!     html! { input name="q" hx-get="/search" hx-target="#hits"; ul id="hits" {} }
//! }
//! fn hits(req: &MockRequest<'_>) -> Markup {
//!     html! { li { (req.param("q").unwrap_or_default()) } }
//! }
//!
//! let catalogue = Catalogue::new()
//!     .fixture(Fixture::fragment("search", "Search box", card))
//!     .mock(Method::Get, "/search", hits);
//! assert_eq!(catalogue.validate(), Ok(()));
//! let hit = catalogue.respond(&MockRequest::new(Method::Get, "/search").query("q=ada"));
//! assert_eq!(hit.map(maud::Markup::into_string).as_deref(), Some("<li>ada</li>"));
//! ```

use maud::Markup;

use crate::assets::AssetUrls;
use crate::document::Document;

/// What a fixture renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A complete document, served as it is.
    Page,
    /// A fragment. The catalogue's shell wraps it in a document.
    Fragment,
}

/// One mock layout, component or state.
#[derive(Clone, Copy)]
pub struct Fixture {
    /// The URL segment: lowercase ASCII letters, digits and `-`.
    pub id: &'static str,
    /// What the index shows.
    pub title: &'static str,
    /// The index heading it sits under.
    pub group: &'static str,
    /// A page, or a fragment.
    pub kind: Kind,
    /// Renders the markup.
    pub render: fn(&dyn AssetUrls) -> Markup,
}

impl std::fmt::Debug for Fixture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fixture")
            .field("id", &self.id)
            .field("group", &self.group)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Fixture {
    /// A complete page, in the `Pages` group.
    #[must_use]
    pub const fn page(
        id: &'static str,
        title: &'static str,
        render: fn(&dyn AssetUrls) -> Markup,
    ) -> Self {
        Self {
            id,
            title,
            group: "Pages",
            kind: Kind::Page,
            render,
        }
    }

    /// A fragment, in the `Components` group.
    #[must_use]
    pub const fn fragment(
        id: &'static str,
        title: &'static str,
        render: fn(&dyn AssetUrls) -> Markup,
    ) -> Self {
        Self {
            id,
            title,
            group: "Components",
            kind: Kind::Fragment,
            render,
        }
    }

    /// Put the fixture under another index heading.
    #[must_use]
    pub const fn group(mut self, group: &'static str) -> Self {
        self.group = group;
        self
    }
}

/// An HTTP method a mock route answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Method {
    /// `GET`
    Get,
    /// `POST`
    Post,
    /// `PUT`
    Put,
    /// `PATCH`
    Patch,
    /// `DELETE`
    Delete,
}

impl Method {
    /// The method for an upper-case request-line word, or `None`.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "GET" => Some(Self::Get),
            "POST" => Some(Self::Post),
            "PUT" => Some(Self::Put),
            "PATCH" => Some(Self::Patch),
            "DELETE" => Some(Self::Delete),
            _ => None,
        }
    }
}

/// The parts of a request that a mock route reads.
#[derive(Debug, Clone)]
pub struct MockRequest<'a> {
    /// The method.
    pub method: Method,
    /// The path, with no query string.
    pub path: &'a str,
    /// The query string, with no `?`.
    pub query: &'a str,
    /// The body, for a form post (`application/x-www-form-urlencoded`).
    pub body: &'a str,
    /// The `HX-Target` header.
    pub hx_target: Option<&'a str>,
    path_params: Vec<(&'a str, &'a str)>,
}

impl<'a> MockRequest<'a> {
    /// A request with no query, body or headers.
    #[must_use]
    pub const fn new(method: Method, path: &'a str) -> Self {
        Self {
            method,
            path,
            query: "",
            body: "",
            hx_target: None,
            path_params: Vec::new(),
        }
    }

    /// Set the query string.
    #[must_use]
    pub const fn query(mut self, query: &'a str) -> Self {
        self.query = query;
        self
    }

    /// Set the form body.
    #[must_use]
    pub const fn body(mut self, body: &'a str) -> Self {
        self.body = body;
        self
    }

    /// Set the `HX-Target` header.
    #[must_use]
    pub const fn hx_target(mut self, target: &'a str) -> Self {
        self.hx_target = Some(target);
        self
    }

    /// The first value of `name` in the query string, else in the form body,
    /// decoded.
    #[must_use]
    pub fn param(&self, name: &str) -> Option<String> {
        [self.query, self.body]
            .into_iter()
            .flat_map(|form| form.split('&'))
            .find_map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                (form_decode(key) == name).then(|| form_decode(value))
            })
    }

    /// The path segment that a `{name}` in the mock route matched.
    #[must_use]
    pub fn path_param(&self, name: &str) -> Option<&'a str> {
        self.path_params
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    }
}

/// Decode one `application/x-www-form-urlencoded` component. A bad escape
/// stays as it is.
fn form_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    i += 2;
                } else {
                    out.push(b'%');
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A route that answers an htmx request with a fragment.
#[derive(Clone, Copy)]
pub struct Mock {
    /// The method it answers.
    pub method: Method,
    /// The path it answers. A `{name}` segment matches any one segment.
    pub path: &'static str,
    /// Builds the fragment.
    pub respond: fn(&MockRequest<'_>) -> Markup,
}

impl std::fmt::Debug for Mock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mock")
            .field("method", &self.method)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Mock {
    /// The `{name}` values when `path` matches this route.
    fn matches<'a>(&self, path: &'a str) -> Option<Vec<(&'static str, &'a str)>> {
        let mut route = self.path.split('/');
        let mut given = path.split('/');
        let mut params = Vec::new();
        loop {
            match (route.next(), given.next()) {
                (None, None) => return Some(params),
                (Some(want), Some(got)) => {
                    if let Some(name) = want.strip_prefix('{').and_then(|n| n.strip_suffix('}')) {
                        if got.is_empty() {
                            return None;
                        }
                        params.push((name, got));
                    } else if want != got {
                        return None;
                    }
                }
                _ => return None,
            }
        }
    }
}

/// A problem [`Catalogue::validate`] finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogueError {
    /// Two fixtures share this id.
    DuplicateFixture(String),
    /// This fixture id is empty or has a character other than `a-z`, `0-9`
    /// and `-`.
    BadFixtureId(String),
    /// Two mocks answer this method and path.
    DuplicateMock(Method, String),
    /// This mock path does not start with `/`.
    BadMockPath(String),
}

impl std::fmt::Display for CatalogueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateFixture(id) => write!(f, "two fixtures have the id `{id}`"),
            Self::BadFixtureId(id) => {
                write!(f, "fixture id `{id}` must use only a-z, 0-9 and -")
            }
            Self::DuplicateMock(method, path) => {
                write!(f, "two mocks answer {method:?} {path}")
            }
            Self::BadMockPath(path) => write!(f, "mock path `{path}` must start with /"),
        }
    }
}

impl std::error::Error for CatalogueError {}

/// The document a fragment fixture is shown in.
fn bare_shell(title: &str, body: Markup) -> Document {
    Document::new(title, body)
}

/// Every fixture and mock route of a UI crate.
#[derive(Debug, Clone)]
pub struct Catalogue {
    fixtures: Vec<Fixture>,
    mocks: Vec<Mock>,
    shell: fn(&str, Markup) -> Document,
}

impl Default for Catalogue {
    fn default() -> Self {
        Self::new()
    }
}

impl Catalogue {
    /// An empty catalogue. A fragment is shown in a bare [`Document`] until
    /// [`Catalogue::shell`] sets the app's layout.
    #[must_use]
    pub fn new() -> Self {
        Self {
            fixtures: Vec::new(),
            mocks: Vec::new(),
            shell: bare_shell,
        }
    }

    /// The document each fragment fixture is shown in, from its title and
    /// markup. Give it the app's stylesheets and scripts.
    #[must_use]
    pub fn shell(mut self, shell: fn(&str, Markup) -> Document) -> Self {
        self.shell = shell;
        self
    }

    /// Add a fixture. The index lists fixtures in the order they are added.
    #[must_use]
    pub fn fixture(mut self, fixture: Fixture) -> Self {
        self.fixtures.push(fixture);
        self
    }

    /// Add a mock route. The first route that matches a request answers it.
    #[must_use]
    pub fn mock(
        mut self,
        method: Method,
        path: &'static str,
        respond: fn(&MockRequest<'_>) -> Markup,
    ) -> Self {
        self.mocks.push(Mock {
            method,
            path,
            respond,
        });
        self
    }

    /// Every fixture, in index order.
    #[must_use]
    pub fn fixtures(&self) -> &[Fixture] {
        &self.fixtures
    }

    /// Every mock route.
    #[must_use]
    pub fn mocks(&self) -> &[Mock] {
        &self.mocks
    }

    /// The fixture with this id.
    #[must_use]
    pub fn find(&self, id: &str) -> Option<&Fixture> {
        self.fixtures.iter().find(|f| f.id == id)
    }

    /// The served paths of the stylesheets the shell links. A host that
    /// shows a fragment in its own page, such as autumn-web's `/_stories`,
    /// links them too.
    #[must_use]
    pub fn shell_stylesheets(&self) -> Vec<&'static str> {
        (self.shell)("", maud::html! {}).stylesheets().to_vec()
    }

    /// The fixture as a complete document: a page as it is, a fragment in
    /// the shell.
    #[must_use]
    pub fn render(&self, fixture: &Fixture, assets: &dyn AssetUrls) -> Markup {
        let markup = (fixture.render)(assets);
        match fixture.kind {
            Kind::Page => markup,
            Kind::Fragment => (self.shell)(fixture.title, markup).render(assets),
        }
    }

    /// The fragment of the first mock route that matches `request`, or
    /// `None`.
    #[must_use]
    pub fn respond(&self, request: &MockRequest<'_>) -> Option<Markup> {
        self.mocks
            .iter()
            .filter(|mock| mock.method == request.method)
            .find_map(|mock| {
                let params = mock.matches(request.path)?;
                let mut request = request.clone();
                request.path_params = params;
                Some((mock.respond)(&request))
            })
    }

    /// Whether a mock route answers `method` on `path`. It calls no route.
    #[must_use]
    pub fn answers(&self, method: Method, path: &str) -> bool {
        self.mocks
            .iter()
            .any(|mock| mock.method == method && mock.matches(path).is_some())
    }

    /// Every problem with ids and routes, or `Ok` for none.
    ///
    /// # Errors
    ///
    /// Returns each duplicate or malformed fixture id and mock route.
    pub fn validate(&self) -> Result<(), Vec<CatalogueError>> {
        let mut errors = Vec::new();
        for (i, fixture) in self.fixtures.iter().enumerate() {
            let id = fixture.id;
            let well_formed = !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !well_formed {
                errors.push(CatalogueError::BadFixtureId(id.to_owned()));
            }
            if self.fixtures[..i].iter().any(|f| f.id == id) {
                errors.push(CatalogueError::DuplicateFixture(id.to_owned()));
            }
        }
        for (i, mock) in self.mocks.iter().enumerate() {
            if !mock.path.starts_with('/') {
                errors.push(CatalogueError::BadMockPath(mock.path.to_owned()));
            }
            let seen = self.mocks[..i]
                .iter()
                .any(|m| m.method == mock.method && m.path == mock.path);
            if seen {
                errors.push(CatalogueError::DuplicateMock(
                    mock.method,
                    mock.path.to_owned(),
                ));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled_shell(title: &str, body: Markup) -> Document {
        Document::new(title, body)
            .stylesheet("/static/css/autumn.css")
            .stylesheet("/static/css/app.css")
    }

    #[test]
    fn shell_stylesheets_are_the_shell_links_in_order() {
        assert!(Catalogue::new().shell_stylesheets().is_empty());
        assert_eq!(
            Catalogue::new().shell(styled_shell).shell_stylesheets(),
            ["/static/css/autumn.css", "/static/css/app.css"]
        );
    }

    #[test]
    fn form_decode_handles_plus_escapes_and_bad_escapes() {
        assert_eq!(form_decode("a+b"), "a b");
        assert_eq!(form_decode("l%C3%B6"), "lö");
        assert_eq!(form_decode("100%"), "100%");
        assert_eq!(form_decode("%zz"), "%zz");
        assert_eq!(form_decode("%4"), "%4");
    }

    #[test]
    fn param_without_a_value_is_empty_and_query_wins() {
        let req = MockRequest::new(Method::Post, "/")
            .query("a&b=1")
            .body("b=2");
        assert_eq!(req.param("a").as_deref(), Some(""));
        assert_eq!(req.param("b").as_deref(), Some("1"));
        assert_eq!(req.param("c"), None);
    }

    #[test]
    fn a_param_segment_needs_text() {
        let mock = Mock {
            method: Method::Get,
            path: "/c/{id}",
            respond: |_| maud::html! {},
        };
        assert_eq!(mock.matches("/c/7"), Some(vec![("id", "7")]));
        assert_eq!(mock.matches("/c/"), None);
        assert_eq!(mock.matches("/c"), None);
        assert_eq!(mock.matches("/c/7/x"), None);
    }

    #[test]
    fn errors_read_as_sentences() {
        assert_eq!(
            CatalogueError::DuplicateMock(Method::Get, "/a".into()).to_string(),
            "two mocks answer Get /a"
        );
        assert_eq!(
            CatalogueError::BadFixtureId("X".into()).to_string(),
            "fixture id `X` must use only a-z, 0-9 and -"
        );
        assert_eq!(
            CatalogueError::DuplicateFixture("a".into()).to_string(),
            "two fixtures have the id `a`"
        );
        assert_eq!(
            CatalogueError::BadMockPath("a".into()).to_string(),
            "mock path `a` must start with /"
        );
    }

    #[test]
    fn method_parse_reads_upper_case_words_only() {
        for (word, method) in [
            ("GET", Method::Get),
            ("POST", Method::Post),
            ("PUT", Method::Put),
            ("PATCH", Method::Patch),
            ("DELETE", Method::Delete),
        ] {
            assert_eq!(Method::parse(word), Some(method));
        }
        assert_eq!(Method::parse("get"), None);
        assert_eq!(Method::parse("HEAD"), None);
    }

    #[test]
    fn debug_names_the_route_and_not_the_function() {
        let fixture = Fixture::page("home", "Home", |_| maud::html! {}).group("pages");
        let text = format!("{fixture:?}");
        assert!(
            text.contains("\"home\"") && text.contains("\"pages\""),
            "{text}"
        );
        let mock = Mock {
            method: Method::Delete,
            path: "/x",
            respond: |_| maud::html! {},
        };
        assert_eq!(
            format!("{mock:?}"),
            "Mock { method: Delete, path: \"/x\", .. }"
        );
    }

    #[test]
    fn default_catalogue_is_empty_and_valid() {
        let catalogue = Catalogue::default();
        assert!(catalogue.fixtures().is_empty());
        assert!(catalogue.mocks().is_empty());
        assert_eq!(catalogue.validate(), Ok(()));
    }
}
