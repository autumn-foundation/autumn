//! A local preview server for a [`Catalogue`], with no backend.
//!
//! It serves, with nothing but `std`:
//!
//! - `/`: an index of every fixture, by group.
//! - `/_autumn/ui/fixtures/{id}`: one fixture as a whole page.
//! - The framework scripts at the paths autumn-web serves them
//!   ([`crate::scripts`]), and the tokens with the rules of every widget
//!   family at `/static/css/autumn-widgets.css`.
//! - The app's `static/` directory at `/static/`, custom JavaScript
//!   included. A file there wins over a framework file at the same path,
//!   as a vendored htmx does in autumn-web.
//! - Each plugin's asset directory at `/static/_plugins/{namespace}/`.
//! - Every other request goes to the catalogue's mock routes, so `hx-get`,
//!   `hx-post` and the rest work.
//! - Live reload: the page polls [`LIVE_RELOAD_PATH`]. It reloads when the
//!   preview restarts, or when the state file that `autumn dev` writes
//!   changes.
//!
//! Every response carries the `Content-Security-Policy` that autumn-web
//! sends by default ([`DEFAULT_CSP`]), so a page that breaks the policy
//! breaks in the preview first. Set the app's own policy with
//! [`Preview::csp`].
//!
//! ```no_run
//! use autumn_ui::fixture::{Catalogue, Fixture};
//! use autumn_ui::preview::Preview;
//! use maud::html;
//!
//! let catalogue = Catalogue::new()
//!     .fixture(Fixture::fragment("hello", "Hello", |_| html! { p { "Hello" } }));
//! Preview::new(catalogue)
//!     .static_dir("static")
//!     .bind("127.0.0.1:7878")?
//!     .run()
//! # ; Ok::<(), std::io::Error>(())
//! ```

mod files;
pub mod http;

use std::io::{self, BufReader};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use maud::{Html, html};

pub use self::http::{Request, Response};
use crate::assets::Unhashed;
use crate::document::Document;
use crate::fixture::{Catalogue, Method, MockRequest};
use crate::scripts::{self, LIVE_RELOAD_PATH, LIVE_RELOAD_SCRIPT_PATH};
use crate::widgets_css::WIDGETS_CSS_ALL;

pub use crate::scripts::DEFAULT_CSP;

/// The path prefix of a fixture page.
pub const FIXTURE_PREFIX: &str = "/_autumn/ui/fixtures/";

/// The stylesheet path apps link for the widget styles. The preview serves
/// the tokens and the rules of every widget family there.
pub use crate::widgets_css::WIDGETS_CSS_PATH;

/// The environment variable `autumn dev` sets to the live-reload state file.
pub const RELOAD_STATE_ENV: &str = "AUTUMN_DEV_RELOAD_STATE";

/// The address [`run`] listens on. `autumn dev --ui` sets it.
pub const ADDR_ENV: &str = "AUTUMN_UI_ADDR";

/// The address [`run`] listens on when [`ADDR_ENV`] is not set.
pub const DEFAULT_ADDR: &str = "127.0.0.1:7878";

/// The app's `static/` directory. `autumn dev --ui` sets it.
pub const STATIC_DIR_ENV: &str = "AUTUMN_UI_STATIC_DIR";

/// Plugin asset directories, one `namespace=dir` per line. `autumn dev --ui`
/// sets it from `[dev.ui_plugin_assets]` in `autumn.toml`.
pub const PLUGIN_ASSETS_ENV: &str = "AUTUMN_UI_PLUGIN_ASSETS";

/// The app's `Content-Security-Policy`. `autumn dev --ui` sets it from
/// `security.headers.content_security_policy` in `autumn.toml`.
pub const CSP_ENV: &str = "AUTUMN_UI_CSP";

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";

/// A preview of one catalogue. Build it, then [`Preview::bind`] it.
#[derive(Debug, Clone)]
pub struct Preview {
    catalogue: Catalogue,
    static_dir: Option<PathBuf>,
    plugins: Vec<(String, PathBuf)>,
    csp: String,
    reload_state: Option<PathBuf>,
    started: u128,
}

impl Preview {
    /// A preview of `catalogue`, with the default policy and no
    /// directories.
    #[must_use]
    pub fn new(catalogue: Catalogue) -> Self {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        Self {
            catalogue,
            static_dir: None,
            plugins: Vec::new(),
            csp: DEFAULT_CSP.to_owned(),
            reload_state: std::env::var_os(RELOAD_STATE_ENV).map(PathBuf::from),
            started,
        }
    }

    /// Serve this directory at `/static/`, as the app's `static/`.
    #[must_use]
    pub fn static_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.static_dir = Some(dir.into());
        self
    }

    /// Serve a plugin's asset directory at `/static/_plugins/{namespace}/`,
    /// where autumn-web mounts that plugin's bundle.
    #[must_use]
    pub fn plugin_assets(mut self, namespace: &str, dir: impl Into<PathBuf>) -> Self {
        self.plugins.push((namespace.to_owned(), dir.into()));
        self
    }

    /// Send this `Content-Security-Policy` instead of [`DEFAULT_CSP`]. An
    /// empty policy sends no header.
    #[must_use]
    pub fn csp(mut self, policy: &str) -> Self {
        policy.clone_into(&mut self.csp);
        self
    }

    /// Answer the live-reload poll from this file, which `autumn dev`
    /// rewrites on each rebuild. By default the preview reads the path from
    /// [`RELOAD_STATE_ENV`].
    #[must_use]
    pub fn reload_state_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.reload_state = Some(file.into());
        self
    }

    /// A preview of `catalogue` with the settings `autumn dev --ui` passes:
    /// [`STATIC_DIR_ENV`], [`PLUGIN_ASSETS_ENV`], [`CSP_ENV`] and
    /// [`RELOAD_STATE_ENV`]. A variable that is not set keeps the default.
    #[must_use]
    pub fn from_env(catalogue: Catalogue) -> Self {
        Self::new(catalogue).configure(|key| std::env::var(key).ok())
    }

    fn configure(mut self, get: impl Fn(&str) -> Option<String>) -> Self {
        if let Some(dir) = get(STATIC_DIR_ENV) {
            self = self.static_dir(dir);
        }
        if let Some(list) = get(PLUGIN_ASSETS_ENV) {
            for (namespace, dir) in list.lines().filter_map(|line| line.split_once('=')) {
                if !namespace.is_empty() && !dir.is_empty() {
                    self = self.plugin_assets(namespace, dir);
                }
            }
        }
        if let Some(policy) = get(CSP_ENV) {
            self = self.csp(&policy);
        }
        if let Some(file) = get(RELOAD_STATE_ENV) {
            self = self.reload_state_file(file);
        }
        self
    }

    /// The bytes this preview serves at `path` with a `GET`, or `None` when
    /// it answers with an error.
    #[must_use]
    pub fn fetch(&self, path: &str) -> Option<Vec<u8>> {
        self.get(path)
            .filter(|response| response.status == 200)
            .map(|response| response.body)
    }

    /// Run [`check::catalogue_with`](crate::check::catalogue_with) over
    /// this preview's catalogue, with the files it serves.
    ///
    /// # Errors
    ///
    /// Returns every problem found, sorted.
    pub fn check(&self) -> Result<(), Vec<crate::check::Problem>> {
        crate::check::catalogue_with(&self.catalogue, &|path| self.fetch(path))
    }

    /// Listen on `addr`. Use a loopback address: the preview has no
    /// authentication.
    ///
    /// # Errors
    ///
    /// Returns an error when the address cannot be bound.
    pub fn bind(self, addr: impl ToSocketAddrs) -> io::Result<Server> {
        Ok(Server {
            listener: TcpListener::bind(addr)?,
            preview: Arc::new(self),
        })
    }

    /// The response to `request`.
    #[must_use]
    pub fn handle(&self, request: &Request) -> Response {
        let mut response = self.route(request);
        response
            .headers
            .push(("Cache-Control", "no-store".to_owned()));
        response
            .headers
            .push(("X-Content-Type-Options", "nosniff".to_owned()));
        if !self.csp.is_empty() {
            response
                .headers
                .push(("Content-Security-Policy", self.csp.clone()));
        }
        response
    }

    fn route(&self, request: &Request) -> Response {
        let Some(method) = Method::parse(&request.method)
            .or_else(|| (request.method == "HEAD").then_some(Method::Get))
        else {
            return Response::new(405, "text/plain; charset=utf-8", "method not allowed");
        };
        let path = request.path();
        if method == Method::Get
            && let Some(response) = self.get(path)
        {
            return response;
        }
        let body = String::from_utf8_lossy(&request.body);
        let mut mock = MockRequest::new(method, path)
            .query(request.query())
            .body(&body);
        if let Some(target) = request.header_value("hx-target") {
            mock = mock.hx_target(target);
        }
        self.catalogue.respond(&mock).map_or_else(
            || not_found(path),
            |markup| Response::new(200, HTML, markup.into_string()),
        )
    }

    /// The answer to a `GET` that is not a mock route, or `None`.
    fn get(&self, path: &str) -> Option<Response> {
        if path == "/" {
            return Some(page(self.index()));
        }
        if let Some(id) = path.strip_prefix(FIXTURE_PREFIX) {
            return Some(self.catalogue.find(id).map_or_else(
                || not_found(path),
                |fixture| page(self.catalogue.render(fixture, &Unhashed)),
            ));
        }
        if path == LIVE_RELOAD_PATH {
            return Some(self.reload_state());
        }
        if let Some(rest) = path.strip_prefix("/static/_plugins/") {
            let (namespace, rest) = rest.split_once('/')?;
            let (_, dir) = self.plugins.iter().find(|(ns, _)| ns == namespace)?;
            return Some(file(dir, rest).unwrap_or_else(|| not_found(path)));
        }
        if let Some(rest) = path.strip_prefix("/static/")
            && let Some(dir) = &self.static_dir
            && let Some(response) = file(dir, rest)
        {
            return Some(response);
        }
        framework_file(path)
    }

    fn reload_state(&self) -> Response {
        let body = self
            .reload_state
            .as_ref()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .unwrap_or_else(|| format!(r#"{{"version":{},"kind":"full"}}"#, self.started));
        Response::new(200, "application/json", body)
    }

    fn index(&self) -> Html {
        let fixtures = self.catalogue.fixtures();
        let mut groups: Vec<&str> = Vec::new();
        for fixture in fixtures {
            if !groups.contains(&fixture.group) {
                groups.push(fixture.group);
            }
        }
        let body = html! {
            main {
                h1 { "Fixtures" }
                @if fixtures.is_empty() {
                    p { "The catalogue has no fixtures." }
                }
                @for group in &groups {
                    section {
                        @if !group.is_empty() { h2 { (group) } }
                        ul {
                            @for fixture in fixtures.iter().filter(|f| f.group == *group) {
                                li {
                                    a href={ (FIXTURE_PREFIX) (fixture.id) } { (fixture.title) }
                                }
                            }
                        }
                    }
                }
            }
        };
        Document::new("Autumn UI preview", body)
            .stylesheet(WIDGETS_CSS_PATH)
            .render(&Unhashed)
    }
}

/// A full page, with the live-reload client added to its head.
fn page(markup: Html) -> Response {
    let mut html = markup.into_string();
    let tag = format!(r#"<script src="{LIVE_RELOAD_SCRIPT_PATH}" defer></script>"#);
    match html.find("</head>") {
        Some(at) => html.insert_str(at, &tag),
        None => html.push_str(&tag),
    }
    Response::new(200, HTML, html)
}

fn not_found(path: &str) -> Response {
    let body = html! { p { "Nothing here: " code { (path) } } };
    Response::new(404, HTML, body.into_string())
}

fn file(dir: &std::path::Path, rest: &str) -> Option<Response> {
    let path = files::resolve(dir, rest)?;
    let bytes = std::fs::read(&path).ok()?;
    Some(Response::new(200, files::content_type(&path), bytes))
}

/// A file the framework serves itself, by its served path.
fn framework_file(path: &str) -> Option<Response> {
    let (content_type, body): (&str, &[u8]) = match path {
        scripts::HTMX_JS_PATH => (JS, scripts::HTMX_JS),
        scripts::HTMX_SSE_JS_PATH => (JS, scripts::HTMX_SSE_JS),
        scripts::IDIOMORPH_JS_PATH => (JS, scripts::IDIOMORPH_JS),
        scripts::HTMX_CSRF_JS_PATH => (JS, scripts::HTMX_CSRF_JS.as_bytes()),
        scripts::THEME_JS_PATH => (JS, scripts::THEME_JS.as_bytes()),
        scripts::CSRF_JS_PATH => (JS, scripts::CSRF_JS.as_bytes()),
        LIVE_RELOAD_SCRIPT_PATH => (JS, scripts::LIVE_RELOAD_JS.as_bytes()),
        WIDGETS_CSS_PATH => ("text/css; charset=utf-8", WIDGETS_CSS_ALL.as_bytes()),
        _ => return None,
    };
    Some(Response::new(200, content_type, body))
}

/// A bound preview. [`Server::run`] serves it.
#[derive(Debug)]
pub struct Server {
    listener: TcpListener,
    preview: Arc<Preview>,
}

impl Server {
    /// The address it listens on, with the port the system chose for `:0`.
    ///
    /// # Errors
    ///
    /// Returns an error when the socket cannot report its address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serve until the process ends, one thread per connection.
    ///
    /// # Errors
    ///
    /// Returns an error when accepting a connection fails.
    pub fn run(self) -> io::Result<()> {
        for stream in self.listener.incoming() {
            let stream = stream?;
            let preview = Arc::clone(&self.preview);
            std::thread::spawn(move || {
                // A client that hangs up early is not the preview's problem.
                let _ = serve(&preview, stream);
            });
        }
        Ok(())
    }
}

/// Serve `catalogue` as `autumn dev --ui` expects: settings from
/// [`Preview::from_env`], on [`ADDR_ENV`] or [`DEFAULT_ADDR`]. A UI crate's
/// preview binary calls only this.
///
/// ```no_run
/// fn main() -> std::io::Result<()> {
///     autumn_ui::preview::run(autumn_ui::fixture::Catalogue::new())
/// }
/// ```
///
/// # Errors
///
/// Returns an error when the catalogue is not valid, the address cannot be
/// bound, or accepting a connection fails.
pub fn run(catalogue: Catalogue) -> io::Result<()> {
    let server = bind_from(catalogue, |key| std::env::var(key).ok())?;
    eprintln!("  UI preview at http://{}/", server.local_addr()?);
    server.run()
}

/// Check `catalogue`, then bind a preview with the settings `get` reads.
fn bind_from(catalogue: Catalogue, get: impl Fn(&str) -> Option<String>) -> io::Result<Server> {
    if let Err(errors) = catalogue.validate() {
        let message = errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ");
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    }
    let addr = addr_from(&get);
    Preview::new(catalogue).configure(get).bind(addr)
}

fn addr_from(get: impl Fn(&str) -> Option<String>) -> String {
    get(ADDR_ENV).unwrap_or_else(|| DEFAULT_ADDR.to_owned())
}

fn serve(preview: &Preview, stream: TcpStream) -> io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let (response, head_only) = match http::read_request(&mut reader) {
        Ok(request) => (preview.handle(&request), request.method == "HEAD"),
        Err(error) => (
            Response::new(400, "text/plain; charset=utf-8", error.to_string()),
            false,
        ),
    };
    http::write_response(&mut writer, &response, head_only)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::Fixture;

    fn hello(_: &dyn crate::AssetUrls) -> maud::Html {
        maud::html! { p { "Hello" } }
    }

    #[test]
    fn an_invalid_catalogue_is_not_served() {
        let catalogue = Catalogue::new()
            .fixture(Fixture::fragment("hello", "Hello", hello))
            .fixture(Fixture::fragment("hello", "Again", hello));
        let Err(error) = bind_from(catalogue, |_| None) else {
            panic!("an invalid catalogue must be refused");
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("`hello`"));
    }

    #[test]
    fn the_preview_binds_the_address_it_is_given() {
        let catalogue = Catalogue::new().fixture(Fixture::fragment("hello", "Hello", hello));
        let server = bind_from(catalogue, |key| {
            (key == ADDR_ENV).then(|| "127.0.0.1:0".to_owned())
        })
        .expect("binds");
        assert!(server.local_addr().expect("address").ip().is_loopback());
        let bad = bind_from(Catalogue::new(), |key| {
            (key == ADDR_ENV).then(|| "not an address".to_owned())
        });
        assert!(bad.is_err());
    }

    #[test]
    fn from_env_reads_the_process_environment() {
        let preview = Preview::from_env(Catalogue::new());
        assert_eq!(preview.handle(&Request::new("GET", "/")).status, 200);
    }

    #[test]
    fn page_adds_the_reload_client_to_the_head_or_the_end() {
        let with_head = page(maud::Html::from_already_escaped(
            "<html><head></head></html>".to_owned(),
        ));
        assert!(with_head.text().contains(&format!(
            r#"<script src="{LIVE_RELOAD_SCRIPT_PATH}" defer></script></head>"#
        )));
        let bare = page(maud::Html::from_already_escaped("<p>x</p>".to_owned()));
        assert!(bare.text().ends_with("defer></script>"));
    }

    #[test]
    fn the_preview_serves_the_theme_and_csrf_scripts() {
        for (path, body) in [
            (scripts::THEME_JS_PATH, scripts::THEME_JS),
            (scripts::CSRF_JS_PATH, scripts::CSRF_JS),
        ] {
            assert_eq!(
                framework_file(path).map(|r| r.body.len()),
                Some(body.len()),
                "{path}"
            );
        }
    }

    #[test]
    fn a_bad_static_path_is_not_a_framework_file() {
        assert!(framework_file("/static/js/other.js").is_none());
        assert_eq!(
            framework_file(scripts::HTMX_JS_PATH).map(|r| r.body.len()),
            Some(scripts::HTMX_JS.len())
        );
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn settings_from_the_environment() {
        let preview = Preview::new(Catalogue::new()).configure(env(&[
            (STATIC_DIR_ENV, "app/static"),
            (
                PLUGIN_ASSETS_ENV,
                "motion=plugins/motion/assets\n\nbad\n=x\nmaps=m",
            ),
            (CSP_ENV, "default-src 'none'"),
            (RELOAD_STATE_ENV, "target/autumn/live-reload.json"),
        ]));
        assert_eq!(preview.static_dir, Some(PathBuf::from("app/static")));
        assert_eq!(
            preview.plugins,
            vec![
                ("motion".to_owned(), PathBuf::from("plugins/motion/assets")),
                ("maps".to_owned(), PathBuf::from("m")),
            ]
        );
        assert_eq!(preview.csp, "default-src 'none'");
        assert_eq!(
            preview.reload_state,
            Some(PathBuf::from("target/autumn/live-reload.json"))
        );
    }

    #[test]
    fn an_empty_environment_keeps_the_defaults() {
        let preview = Preview::new(Catalogue::new())
            .static_dir("static")
            .configure(env(&[]));
        assert_eq!(preview.static_dir, Some(PathBuf::from("static")));
        assert!(preview.plugins.is_empty());
        assert_eq!(preview.csp, DEFAULT_CSP);
        assert_eq!(addr_from(env(&[])), DEFAULT_ADDR);
        assert_eq!(
            addr_from(env(&[(ADDR_ENV, "127.0.0.1:9000")])),
            "127.0.0.1:9000"
        );
    }
}
