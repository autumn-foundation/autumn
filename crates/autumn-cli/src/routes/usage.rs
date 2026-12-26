//! `autumn routes usage`: join the route table with an access log.
//!
//! The route table says what the app serves. The access log says what was
//! asked for: each `autumn::access` record holds the method and the matched
//! route pattern (`/items/{id}`), which is the same text the table lists. The
//! join answers two questions neither side answers alone:
//!
//! - **Which routes had no request?** Candidates to delete.
//! - **Which routes had requests, but are not in this build?** Give it the
//!   log of the running release and the code about to replace it, and each
//!   row is a route whose callers get a 404 after the deploy.
//!
//! A logged pattern is not compared as text. `/posts/{id}` and
//! `/posts/{slug}` take the same requests, and the requests of a removed
//! `/posts/new` still land on `/posts/{id}`, so neither is reported as gone.
//! See [`covers`].
//!
//! Exit codes: `0` every route with requests is in the build, `2` at least
//! one is not, `1` the log or the route table could not be read.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use autumn_web::config::AutumnConfig;
use jiff::Timestamp;

use super::{
    AppBinaryError, CargoFeatures, CargoProfile, RouteInfo, RoutesError, compile_binary_with,
    dump_routes, find_binary_in_profile, sort_routes,
};
use crate::canary_verdict::SampleReader;
use crate::exit::Exit;
use crate::log_line::LogLine;
use crate::slo::check::read_log;
use crate::text_width::display_width;

/// The exit code when a route with requests is not in the build.
pub const EXIT_GONE: i32 = 2;

/// The route label of a request that matched no route.
const UNMATCHED: &str = "_unmatched";

/// Options of `autumn routes usage`.
pub struct UsageOptions<'a> {
    pub package: Option<&'a str>,
    pub bin: Option<&'a str>,
    pub features: CargoFeatures,
    pub profile: CargoProfile,
    /// The access log. `-` is standard input.
    pub log: &'a Path,
    /// A listing from `autumn routes --format json`, read in place of
    /// building the app.
    pub routes: Option<&'a Path>,
    /// The listing of the release that wrote the log. A route it does not
    /// have either is not reported as missing.
    pub old_routes: Option<&'a Path>,
    /// Path prefixes whose missing routes are not reported.
    pub ignore: &'a [String],
}

/// Why `autumn routes usage` could not compare the two.
#[derive(Debug, thiserror::Error)]
pub enum UsageError {
    /// The app could not be built or run, or its listing could not be parsed.
    #[error(transparent)]
    Routes(#[from] RoutesError),
    /// The `--routes` file cannot be read.
    #[error("Failed to read {}: {source}", path.display())]
    ReadListing {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The `--routes` file is not a route listing.
    #[error(
        "{} is not a route listing: {source}\nWrite one with `autumn routes --format json`.",
        path.display()
    )]
    ParseListing {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    /// The log cannot be read.
    #[error("Failed to read the log {origin}: {source}")]
    ReadLog {
        origin: String,
        #[source]
        source: std::io::Error,
    },
    /// The log holds no access-log record.
    #[error(
        "{origin} holds no access-log record (a line with a method, a route, a status and a \
         duration_ms), so it cannot say which routes are used. Is `log.access_log` on?"
    )]
    NoRequests { origin: String },
}

impl From<AppBinaryError> for UsageError {
    fn from(error: AppBinaryError) -> Self {
        Self::Routes(error.into())
    }
}

impl From<UsageError> for Exit {
    fn from(error: UsageError) -> Self {
        match error {
            UsageError::Routes(error) => error.into(),
            other => Self::failure(format!("\u{2717} {other}")),
        }
    }
}

/// The requests of one route.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Traffic {
    pub requests: u64,
    /// The latest request with a timestamp.
    pub last: Option<Timestamp>,
}

impl Traffic {
    fn add(&mut self, other: Self) {
        self.requests = self.requests.saturating_add(other.requests);
        self.last = self.last.max(other.last);
    }
}

/// What an access log says about routes.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct AccessLog {
    /// The requests of each `(method, route pattern)`.
    pub routes: HashMap<(String, String), Traffic>,
    /// Every access-log record.
    pub requests: u64,
    /// Records of a request that matched no route.
    pub unmatched: u64,
    /// Records of a request whose path matched a route that does not take
    /// its method (`405`).
    pub refused: u64,
    /// The time of the first and of the last record.
    pub span: Option<(Timestamp, Timestamp)>,
}

/// Reads every access-log record in `reader`. Other lines are skipped, so a
/// whole application log is fine.
///
/// # Errors
///
/// The reader's I/O error.
pub fn read_access_log(reader: impl BufRead) -> std::io::Result<AccessLog> {
    let mut log = AccessLog::default();
    for line in reader.lines() {
        let line = line?;
        let Some(line) = LogLine::parse(&line).filter(|line| !line.is_comment()) else {
            continue;
        };
        if line.request_ms().is_none() || SampleReader::access_record(&line).is_none() {
            continue;
        }
        let (Some(method), Some(route)) = (line.field("method"), line.field("route")) else {
            continue;
        };
        let at = line.timestamp();
        log.requests += 1;
        if let Some(at) = at {
            let (first, last) = log.span.unwrap_or((at, at));
            log.span = Some((first.min(at), last.max(at)));
        }
        if route == UNMATCHED {
            log.unmatched += 1;
        } else if line.status() == Some(405) {
            log.refused += 1;
        } else {
            log.routes
                .entry((method.to_ascii_uppercase(), route.to_owned()))
                .or_default()
                .add(Traffic {
                    requests: 1,
                    last: at,
                });
        }
    }
    Ok(log)
}

/// A route with requests that the build does not have.
#[derive(Debug, PartialEq, Eq)]
pub struct Gone {
    pub method: String,
    pub route: String,
    pub traffic: Traffic,
}

/// The route table joined with an access log.
#[derive(Debug)]
pub struct Usage {
    /// Routes with requests, the busiest first.
    pub used: Vec<(RouteInfo, Traffic)>,
    /// App and plugin routes with no request in the log.
    pub idle: Vec<RouteInfo>,
    /// App and plugin routes with no request in the log because
    /// `log.access_log_exclude` keeps them out of it.
    pub unlogged: Vec<RouteInfo>,
    /// Routes with requests that are not in the build, the busiest first.
    pub gone: Vec<Gone>,
    /// Requests of missing routes under an `--ignore` prefix.
    pub ignored: u64,
    /// Requests of routes the old listing does not have either: endpoints
    /// `autumn routes` cannot list, such as an MCP endpoint.
    pub unlisted: u64,
}

/// What the join needs to know besides the routes and the log.
#[derive(Debug, Default)]
pub struct JoinOptions<'a> {
    /// The routes of the release that wrote the log.
    pub old_routes: Option<&'a [RouteInfo]>,
    /// Path prefixes the access log leaves out.
    pub exclude: &'a [String],
    /// Path prefixes whose missing routes are only counted.
    pub ignore: &'a [String],
    /// The locales each page of this build is also mounted under
    /// (`/en/posts`). The route table lists `/posts` only.
    pub locales: &'a [String],
    /// `i18n.locale_prefix_exclude`: the paths no locale is put before.
    pub locale_exclude: &'a [String],
}

impl JoinOptions<'_> {
    /// Whether this build also mounts `route` under each locale.
    fn has_locale_mounts(&self, route: &RouteInfo) -> bool {
        route.source != "framework"
            && !self.locale_exclude.iter().any(|prefix| {
                let prefix = prefix.strip_suffix("/*").unwrap_or(prefix);
                route.path == prefix || is_under(&route.path, prefix)
            })
    }
}

/// Joins `routes` with `log`.
#[must_use]
pub fn join(mut routes: Vec<RouteInfo>, log: &AccessLog, opts: &JoinOptions<'_>) -> Usage {
    sort_routes(&mut routes);
    let mut traffic = vec![Traffic::default(); routes.len()];
    let mut gone = Vec::new();
    let mut ignored = 0u64;
    let mut unlisted = 0u64;
    for ((method, pattern), &seen) in &log.routes {
        if let Some(serving) = serving(
            &routes,
            method,
            pattern,
            |locale, _| opts.locales.iter().any(|known| known == locale),
            |route| opts.has_locale_mounts(route),
        ) {
            // One path can be listed once per API version. The log does not
            // say which version was asked for, so each row gets the requests.
            for (route, traffic) in routes.iter().zip(&mut traffic) {
                if route.method == serving.method && route.path == serving.path {
                    traffic.add(seen);
                }
            }
        } else if method == "OPTIONS"
            && !opts
                .old_routes
                .is_some_and(|old| listed_in_old(old, method, pattern, opts.locales))
        {
            // The CORS layer answers a preflight. No listed route took it.
        } else if opts.ignore.iter().any(|prefix| is_under(pattern, prefix)) {
            ignored = ignored.saturating_add(seen.requests);
        } else if opts
            .old_routes
            .is_some_and(|old| !listed_in_old(old, method, pattern, opts.locales))
        {
            unlisted = unlisted.saturating_add(seen.requests);
        } else {
            gone.push(Gone {
                method: method.clone(),
                route: pattern.clone(),
                traffic: seen,
            });
        }
    }
    gone.sort_by(|a, b| {
        (Reverse(a.traffic.requests), &a.route, &a.method).cmp(&(
            Reverse(b.traffic.requests),
            &b.route,
            &b.method,
        ))
    });

    let mut usage = Usage {
        used: Vec::new(),
        idle: Vec::new(),
        unlogged: Vec::new(),
        gone,
        ignored,
        unlisted,
    };
    for (route, traffic) in routes.into_iter().zip(traffic) {
        if traffic.requests > 0 {
            usage.used.push((route, traffic));
        } else if route.source == "framework" {
            // Not the app's to delete.
        } else if opts
            .exclude
            .iter()
            .any(|prefix| is_under(&route.path, prefix))
        {
            usage.unlogged.push(route);
        } else {
            usage.idle.push(route);
        }
    }
    usage
        .used
        .sort_by_key(|(_, traffic)| Reverse(traffic.requests));
    usage
}

/// The route of `routes` that takes the requests logged as `method` and
/// `pattern`. As in the router, the path is picked first and the method
/// second: when the picked path does not take the method, the request gets a
/// `405`, though a more general path takes it. A leading locale is taken off
/// first.
fn serving<'r>(
    routes: &'r [RouteInfo],
    method: &str,
    pattern: &str,
    is_locale: impl Fn(&str, &str) -> bool,
    has_locale_mounts: impl Fn(&RouteInfo) -> bool,
) -> Option<&'r RouteInfo> {
    // `/en/about` is the `/about` page, though a route such as
    // `/{user}/about` covers it too.
    let page = pattern.strip_prefix('/').and_then(|path| {
        let (locale, page) = path.split_once('/').unwrap_or((path, ""));
        is_locale(locale, page).then(|| format!("/{page}"))
    });
    page.map(|page| {
        picked(
            routes.iter().filter(|route| has_locale_mounts(route)),
            &page,
        )
    })
    .filter(|picked| !picked.is_empty())
    .unwrap_or_else(|| picked(routes.iter(), pattern))
    .into_iter()
    .filter(|route| takes_method(&route.method, method))
    .min_by_key(|route| !route.method.eq_ignore_ascii_case(method))
}

/// Whether the release that wrote the log lists the route. Its locales are
/// not known and can differ from this build's, so a first segment that looks
/// like a two-letter language tag (`es`, `pt-BR`) counts as one: a dropped locale is
/// reported, not taken for an endpoint no listing has.
fn listed_in_old(old: &[RouteInfo], method: &str, pattern: &str, locales: &[String]) -> bool {
    let is_locale = |locale: &str, page: &str| {
        let language = locale.split(['-', '_']).next().unwrap_or(locale);
        locales.iter().any(|known| known == locale)
            || (!page.is_empty()
                && language.len() == 2
                && language.bytes().all(|byte| byte.is_ascii_lowercase()))
    };
    serving(old, method, pattern, is_locale, |route| {
        route.source != "framework"
    })
    .is_some()
}

/// Every route on the path the router picks for `pattern`.
fn picked<'r>(routes: impl Iterator<Item = &'r RouteInfo>, pattern: &str) -> Vec<&'r RouteInfo> {
    let mut covering: Vec<_> = routes
        .filter(|route| covers(&route.path, pattern))
        .map(|route| (rank(&route.path), route))
        .collect();
    let first = covering.iter().map(|(rank, _)| rank).min().cloned();
    covering.retain(|(rank, _)| Some(rank) == first.as_ref());
    covering.into_iter().map(|(_, route)| route).collect()
}

/// Whether a route listed with `listed` answers a request logged with
/// `logged`. A `GET` route answers `HEAD`, and a WebSocket opens with `GET`
/// (HTTP/1.1) or `CONNECT` (HTTP/2).
fn takes_method(listed: &str, logged: &str) -> bool {
    listed.eq_ignore_ascii_case(logged)
        || match listed {
            "GET" => logged == "HEAD",
            "WS" => logged == "GET" || logged == "CONNECT",
            _ => false,
        }
}

/// One `/`-separated piece of a route pattern.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Segment<'a> {
    /// Fixed text.
    Fixed(&'a str),
    /// A parameter with text before or after it (`{id}.png`): that text.
    Mixed(&'a str, &'a str),
    /// `{name}`: any one segment.
    Param,
    /// `{*name}`: the rest of the path.
    Rest,
}

fn segments(pattern: &str) -> impl Iterator<Item = Segment<'_>> {
    pattern.split('/').map(|segment| {
        // `{{` and `}}` are literal braces.
        let capture = (!segment.contains("{{") && !segment.contains("}}"))
            .then(|| segment.split_once('{'))
            .flatten()
            .and_then(|(before, rest)| {
                let (name, after) = rest.split_once('}')?;
                Some((before, name, after))
            });
        match capture {
            Some(("", name, "")) if name.starts_with('*') => Segment::Rest,
            Some(("", _, "")) => Segment::Param,
            Some((before, _, after)) => Segment::Mixed(before, after),
            None => Segment::Fixed(segment),
        }
    })
}

/// Whether the route pattern `route` matches every path the pattern `logged`
/// matches.
fn covers(route: &str, logged: &str) -> bool {
    let mut logged = segments(logged);
    for own in segments(route) {
        let Some(asked) = logged.next() else {
            return false;
        };
        let matches = match own {
            Segment::Rest => return asked != Segment::Fixed(""),
            Segment::Param => !matches!(asked, Segment::Rest | Segment::Fixed("")),
            Segment::Fixed(_) => own == asked,
            Segment::Mixed(before, after) => match asked {
                Segment::Fixed(text) => text
                    .strip_prefix(before)
                    .and_then(|rest| rest.strip_suffix(after))
                    .is_some_and(|value| !value.is_empty()),
                Segment::Mixed(asked_before, asked_after) => {
                    asked_before.starts_with(before) && asked_after.ends_with(after)
                }
                Segment::Param | Segment::Rest => false,
            },
        };
        if !matches {
            return false;
        }
    }
    logged.next().is_none()
}

/// The order in which the router tries patterns that match one path: fixed
/// text before a parameter, before a catch-all, segment by segment. Of two
/// parameters with text before them, the one with more text is first.
fn rank(pattern: &str) -> Vec<(u8, Reverse<usize>)> {
    segments(pattern)
        .map(|segment| match segment {
            Segment::Fixed(_) => (0, Reverse(0)),
            Segment::Mixed(before, _) => (1, Reverse(before.len())),
            Segment::Param => (2, Reverse(0)),
            Segment::Rest => (3, Reverse(0)),
        })
        .collect()
}

/// Whether `path` is `prefix` or lies under it as a whole path segment.
fn is_under(path: &str, prefix: &str) -> bool {
    let prefix = prefix.trim_end_matches('/');
    !prefix.is_empty()
        && path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The human report.
#[must_use]
pub fn render(usage: &Usage, log: &AccessLog, origin: &str) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "\u{1F342} Route usage: {origin} ({} request(s)",
        log.requests
    );
    if let Some((first, last)) = log.span {
        let _ = write!(out, ", {} to {}", clock(first), clock(last));
    }
    let _ = writeln!(out, ")");

    if !usage.used.is_empty() {
        let _ = writeln!(out, "\n   Routes with requests ({}):", usage.used.len());
        let rows = usage
            .used
            .iter()
            .map(|(route, traffic)| {
                let [method, path, handler] = route_cells(route);
                [
                    traffic.requests.to_string(),
                    method,
                    path,
                    handler,
                    last_seen(*traffic),
                ]
            })
            .collect::<Vec<_>>();
        table(
            &mut out,
            ["requests", "method", "path", "handler", "last"],
            &rows,
        );
    }
    for (title, routes) in [
        ("No request in this log", &usage.idle),
        (
            "Not in the access log (log.access_log_exclude), so not known",
            &usage.unlogged,
        ),
    ] {
        if routes.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n   {title} ({}):", routes.len());
        let rows = routes.iter().map(route_cells).collect::<Vec<_>>();
        table(&mut out, ["method", "path", "handler"], &rows);
    }
    if !usage.gone.is_empty() {
        let _ = writeln!(
            out,
            "\n   \u{274C} Requested, but not in this build ({}):",
            usage.gone.len()
        );
        let rows = usage
            .gone
            .iter()
            .map(|gone| {
                [
                    gone.traffic.requests.to_string(),
                    gone.method.clone(),
                    gone.route.clone(),
                    last_seen(gone.traffic),
                ]
            })
            .collect::<Vec<_>>();
        table(&mut out, ["requests", "method", "path", "last"], &rows);
        let _ = writeln!(
            out,
            "   Their callers get a 404 or a 405 from this build. Pass --ignore <PREFIX> for a\n   \
             route removed on purpose. An endpoint `autumn routes` does not list (MCP, a raw\n   \
             .merge()/.nest() router) shows here too, unless --old-routes is given."
        );
    }

    let notes = notes(usage, log);
    if !notes.is_empty() {
        let _ = writeln!(out);
    }
    for note in notes {
        let _ = writeln!(out, "   {note}");
    }
    out
}

/// What the tables leave out.
fn notes(usage: &Usage, log: &AccessLog) -> Vec<String> {
    let mut notes = Vec::new();
    if log.unmatched > 0 {
        notes.push(format!(
            "{} request(s) matched no route: 404s, and pages served from a static build.",
            log.unmatched
        ));
    }
    if log.refused > 0 {
        notes.push(format!(
            "{} request(s) used a method their route does not take (405).",
            log.refused
        ));
    }
    if usage.ignored > 0 {
        notes.push(format!(
            "{} request(s) to missing routes under --ignore.",
            usage.ignored
        ));
    }
    if usage.unlisted > 0 {
        notes.push(format!(
            "{} request(s) to endpoints the --old-routes listing does not have either: not checked.",
            usage.unlisted
        ));
    }
    notes
}

/// The method, path and handler of a route. A deprecated or sunset API
/// version is named after the handler.
fn route_cells(route: &RouteInfo) -> [String; 3] {
    let handler = match route.status.as_deref() {
        Some(status) if status != "active" => format!("{} ({status})", route.handler),
        _ => route.handler.clone(),
    };
    [route.method.clone(), route.path.clone(), handler]
}

/// Writes `rows` under `headers`, each column as wide as its widest cell.
/// A `requests` column is right-aligned.
fn table<const N: usize>(out: &mut String, headers: [&str; N], rows: &[[String; N]]) {
    let headers = headers.map(str::to_owned);
    let mut widths = [0; N];
    for row in std::iter::once(&headers).chain(rows) {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = display_width(cell).max(*width);
        }
    }
    for row in std::iter::once(&headers).chain(rows) {
        let mut line = String::from("  ");
        for ((cell, &width), header) in row.iter().zip(&widths).zip(&headers) {
            let _ = if header == "requests" {
                write!(line, "  {cell:>width$}")
            } else {
                write!(line, "  {cell:<width$}")
            };
        }
        let _ = writeln!(out, "{}", line.trim_end());
    }
}

/// A time to the second.
fn clock(at: Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn last_seen(traffic: Traffic) -> String {
    traffic.last.map_or_else(|| "-".to_owned(), clock)
}

/// The config the app runs with, or the defaults when it does not load here.
fn load_config() -> AutumnConfig {
    AutumnConfig::load_lenient_unknown_roots().unwrap_or_else(|error| {
        eprintln!("warning: using the default log and i18n settings: {error}");
        AutumnConfig::default()
    })
}

/// Reads a listing that `autumn routes --format json` wrote.
fn read_listing(path: &Path) -> Result<Vec<RouteInfo>, UsageError> {
    let listing = std::fs::read(path).map_err(|source| UsageError::ReadListing {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_slice(&listing).map_err(|source| UsageError::ParseListing {
        path: path.to_owned(),
        source,
    })
}

/// The routes of the app, built and asked for its listing.
fn build_and_list(opts: &UsageOptions<'_>) -> Result<Vec<RouteInfo>, UsageError> {
    compile_binary_with(opts.package, opts.bin, &opts.features, &opts.profile)?;
    let binary = find_binary_in_profile(opts.package, opts.bin, &opts.profile)?;
    Ok(dump_routes(&binary)?)
}

/// Runs `autumn routes usage` and returns the process exit code.
///
/// # Errors
///
/// A [`UsageError`] when the log or the route table cannot be read, or the
/// log holds no access-log record.
pub fn run(opts: &UsageOptions<'_>) -> Result<i32, UsageError> {
    // The log first: a wrong path fails before a long build.
    let (origin, log) = read_log(opts.log, |reader| read_access_log(reader));
    let log = match log {
        Ok(log) => log,
        Err(source) => return Err(UsageError::ReadLog { origin, source }),
    };
    if log.requests == 0 {
        return Err(UsageError::NoRequests { origin });
    }
    let old_routes = opts.old_routes.map(read_listing).transpose()?;
    let routes = opts
        .routes
        .map_or_else(|| build_and_list(opts), read_listing)?;
    let config = load_config();
    let locales = if config.i18n.locale_prefix_enabled {
        config.i18n.supported_locales
    } else {
        Vec::new()
    };
    let usage = join(
        routes,
        &log,
        &JoinOptions {
            old_routes: old_routes.as_deref(),
            exclude: &config.log.access_log_exclude,
            ignore: opts.ignore,
            locales: &locales,
            locale_exclude: &config.i18n.locale_prefix_exclude,
        },
    );
    print!("{}", render(&usage, &log, &origin));
    Ok(if usage.gone.is_empty() { 0 } else { EXIT_GONE })
}

#[cfg(test)]
mod tests;
