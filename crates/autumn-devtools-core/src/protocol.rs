//! The `autumn-devtools/1` wire protocol.
//!
//! Every endpoint lives under [`BASE_PATH`], answers `GET` only, and sends
//! JSON. The server owns [`RequestRecord`]; the panel owns its rows
//! ([`crate::join`]). Neither writes to disk.
//!
//! | Endpoint | Body |
//! | --- | --- |
//! | `/hello` | [`Hello`] |
//! | `/requests?since_seq=N` | [`RequestsPage`] |
//! | `/requests/{request_id}` | [`RequestRecord`], or a [`Problem`] of type [`PROBLEM_EVICTED`] |
//! | `/events` | Server-Sent Events, one [`Event`] each |
//! | `/route?method=GET&pattern=/r/{slug}` | [`RouteContext`] |
//!
//! # Versioning
//!
//! The major version is in [`Hello::protocol`] and in the [`Discovery`]
//! header. Within a major, fields are only added, and both sides ignore
//! fields they do not know: no type here denies unknown fields, and every
//! field added after the first release carries `#[serde(default)]`. The panel
//! supports the current major and the one before it; see [`compatibility`].

use std::fmt;

use serde::{Deserialize, Serialize};

/// The protocol's major version.
pub const PROTOCOL_MAJOR: u32 = 1;

/// The protocol name and major version, as [`Hello::protocol`] carries it.
pub const PROTOCOL: &str = "autumn-devtools/1";

/// The prefix of [`PROTOCOL`] before the major version.
pub const PROTOCOL_PREFIX: &str = "autumn-devtools/";

/// Where the server mounts the protocol. A fixed path: it is a public
/// contract once the extension is listed.
pub const BASE_PATH: &str = "/_autumn/devtools";

/// The header name used in both directions.
///
/// On a dev response it carries the [`Discovery`] value. On a protocol request
/// it must be exactly [`MARKER_VALUE`]: a header a web page cannot send without
/// a CORS preflight, which the server refuses.
pub const HEADER: &str = "x-autumn-devtools";

/// The value a protocol request carries in [`HEADER`].
pub const MARKER_VALUE: &str = "1";

/// The most SQL statements one record keeps. Later statements are counted in
/// [`RequestRecord::queries_dropped`] and not kept.
pub const MAX_QUERIES_PER_RECORD: usize = 500;

/// The most rows the panel keeps in one session.
pub const MAX_PANEL_ROWS: usize = 1_000;

/// Problem type of a `/requests/{id}` lookup whose record left the buffer.
pub const PROBLEM_EVICTED: &str = "https://autumn.dev/problems/devtools/evicted";

/// Problem type of a `/route` lookup that names no mounted route.
pub const PROBLEM_UNKNOWN_ROUTE: &str = "https://autumn.dev/problems/devtools/unknown-route";

/// Problem type of a request the guard refused.
pub const PROBLEM_FORBIDDEN: &str = "https://autumn.dev/problems/devtools/forbidden";

/// Problem type of a malformed query string.
pub const PROBLEM_BAD_REQUEST: &str = "https://autumn.dev/problems/devtools/bad-request";

/// Problem type of a protocol feature this server does not provide.
pub const PROBLEM_UNAVAILABLE: &str = "https://autumn.dev/problems/devtools/unavailable";

// ── Identifiers ──────────────────────────────────────────────────────────────

/// The `X-Request-Id` value of one request. The join key with the browser.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestId(pub String);

impl RequestId {
    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for RequestId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Identifies one run of the server. New on every start, so rows from two
/// runs never merge, and a sequence number is only meaningful with its boot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BootId(pub String);

/// Crockford's base32 alphabet, as ULIDs use it.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

impl BootId {
    /// A ULID from a Unix time in milliseconds and 80 random bits.
    ///
    /// The caller supplies both, so the server can draw them from its injected
    /// clock and entropy and a simulation replays the same id. Bits above 48 in
    /// `unix_ms` and above 80 in `random` are dropped.
    #[must_use]
    pub fn from_parts(unix_ms: u64, random: u128) -> Self {
        const TIME_MASK: u128 = (1 << 48) - 1;
        const RANDOM_MASK: u128 = (1 << 80) - 1;
        let value = ((u128::from(unix_ms) & TIME_MASK) << 80) | (random & RANDOM_MASK);
        let mut out = String::with_capacity(26);
        for i in 0..26u32 {
            // 26 characters of 5 bits cover 130 bits; the first holds the top 3.
            let shift = 125 - 5 * i;
            let index = usize::try_from((value >> shift) & 31).unwrap_or(0);
            out.push(char::from(CROCKFORD[index]));
        }
        Self(out)
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BootId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The position of a record within one boot. Strictly increasing, starting
/// at 1; `Seq(0)` means "before the first record".
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Seq(pub u64);

impl Seq {
    /// The position before any record.
    pub const ZERO: Self = Self(0);

    /// The next position, or `None` at `u64::MAX`.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(n) => Some(Self(n)),
            None => None,
        }
    }
}

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

// ── Version negotiation ──────────────────────────────────────────────────────

/// The major version a protocol name carries, e.g. `1` for
/// `"autumn-devtools/1"`. `None` when the name is not this protocol.
#[must_use]
pub fn parse_major(protocol: &str) -> Option<u32> {
    let rest = protocol.strip_prefix(PROTOCOL_PREFIX)?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// Whether a panel speaking `panel` can read a server speaking `server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compatibility {
    /// Both speak the same major.
    Same,
    /// The server is one major behind the panel, which the panel still reads.
    ServerOneBehind,
    /// The server is newer than the panel: update the extension.
    UpdateExtension,
    /// The server is more than one major behind: update Autumn.
    UpdateAutumn,
}

impl Compatibility {
    /// Whether the panel can go on talking to the server.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Same | Self::ServerOneBehind)
    }
}

/// Decide whether a panel of major `panel` supports a server of major
/// `server`. The panel reads its own major and the one before it.
#[must_use]
pub const fn compatibility(server: u32, panel: u32) -> Compatibility {
    if server == panel {
        Compatibility::Same
    } else if server > panel {
        Compatibility::UpdateExtension
    } else if server + 1 == panel {
        Compatibility::ServerOneBehind
    } else {
        Compatibility::UpdateAutumn
    }
}

// ── Discovery header ─────────────────────────────────────────────────────────

/// The value of [`HEADER`] on every dev response:
/// `v=1; path="/_autumn/devtools"; boot="01JB2K7Q…"`.
///
/// The panel reads it from the first document response to learn that the
/// page comes from an Autumn dev server, which protocol major it speaks, and
/// where the protocol is mounted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    /// The protocol major.
    pub version: u32,
    /// Where the protocol is mounted.
    pub path: String,
    /// The server run that sent the response.
    pub boot: BootId,
}

impl Discovery {
    /// Render the header value.
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            "v={}; path=\"{}\"; boot=\"{}\"",
            self.version, self.path, self.boot
        )
    }

    /// Parse a header value. Unknown parameters are ignored, so a later minor
    /// release can add one. `None` when `v`, `path` or `boot` is missing.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let mut version = None;
        let mut path = None;
        let mut boot = None;
        for part in value.split(';') {
            let Some((key, raw)) = part.trim().split_once('=') else {
                continue;
            };
            let raw = raw.trim();
            let unquoted = raw
                .strip_prefix('"')
                .and_then(|r| r.strip_suffix('"'))
                .unwrap_or(raw);
            match key.trim() {
                "v" => version = unquoted.parse().ok(),
                "path" if unquoted.starts_with('/') => path = Some(unquoted.to_owned()),
                "boot" if !unquoted.is_empty() => boot = Some(BootId(unquoted.to_owned())),
                _ => {}
            }
        }
        Some(Self {
            version: version?,
            path: path?,
            boot: boot?,
        })
    }
}

// ── /hello ───────────────────────────────────────────────────────────────────

/// Capability names a server can list in [`Hello::capabilities`].
pub mod capability {
    /// `/requests` and `/requests/{id}`.
    pub const REQUESTS: &str = "requests";
    /// `/events`.
    pub const EVENTS: &str = "events";
    /// `/route`, backed by the architecture graph.
    pub const ROUTE: &str = "route";
    /// `build` events relayed from `autumn dev`.
    pub const BUILD: &str = "build";
    /// SQL statements captured from the database layer.
    pub const SQL: &str = "sql";
}

/// Whether SQL bind values leave the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqlParams {
    /// Bind values are dropped before a record is stored. The default: a bind
    /// carries no key name the filter could match, so a password in an
    /// `INSERT` would otherwise reach the panel.
    #[default]
    Hide,
    /// Bind values are stored as diesel renders them. An explicit opt-in.
    Show,
}

impl SqlParams {
    /// The config spelling: `"hide"` or `"show"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hide => "hide",
            Self::Show => "show",
        }
    }
}

/// A [`SqlParams`] spelling other than `hide` or `show`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownSqlParams(pub String);

impl fmt::Display for UnknownSqlParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not \"hide\" or \"show\"", self.0)
    }
}

impl std::error::Error for UnknownSqlParams {}

impl std::str::FromStr for SqlParams {
    type Err = UnknownSqlParams;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "hide" => Ok(Self::Hide),
            "show" => Ok(Self::Show),
            _ => Err(UnknownSqlParams(s.to_owned())),
        }
    }
}

/// The answer of `/hello`: who the server is and what it serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// [`PROTOCOL`] of the server.
    pub protocol: String,
    /// The `autumn-web` version, e.g. `"0.12.0"`.
    pub autumn_version: String,
    /// The application's name.
    pub app: String,
    /// The active profile, always `"dev"` when the protocol is served.
    pub profile: String,
    /// This server run.
    pub boot: BootId,
    /// What the server serves; see [`capability`]. Unknown names are ignored.
    pub capabilities: Vec<String>,
    /// How many records the server keeps.
    pub buffer_capacity: usize,
    /// Whether SQL bind values are shown.
    pub sql_params: SqlParams,
}

// ── Request records ──────────────────────────────────────────────────────────

/// One SQL statement a request issued.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryRecord {
    /// The parameterized statement, `$N` placeholders intact.
    pub sql: String,
    /// The bind values as diesel renders them (`[1, "a"]`). Present only
    /// with [`SqlParams::Show`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binds: Option<String>,
    /// How long the statement took, in milliseconds.
    pub duration_ms: f64,
    /// The call site, e.g. `"src/posts.rs:42"`, when the recorder knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

/// A statement template repeated at or above the N+1 threshold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NPlusOne {
    /// The normalized statement (whitespace collapsed, lower-cased).
    pub template: String,
    /// How many times the request issued it.
    pub count: usize,
}

/// The htmx side of a request: the request headers htmx sent and the
/// response headers that steer the swap.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HtmxRequest {
    /// `HX-Trigger`: the id of the element that triggered the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// `HX-Trigger-Name`: the name of that element.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_name: Option<String>,
    /// `HX-Target`: the id of the target element.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// `HX-Current-URL`, with filtered query values scrubbed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_url: Option<String>,
    /// `HX-Boosted: true`.
    #[serde(default)]
    pub boosted: bool,
    /// `HX-History-Restore-Request: true`.
    #[serde(default)]
    pub history_restore: bool,
    /// Response `HX-Trigger`: the events the server asked htmx to fire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_trigger: Option<String>,
    /// Response `HX-Reswap`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reswap: Option<String>,
    /// Response `HX-Retarget`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retarget: Option<String>,
    /// Response `HX-Redirect` or `HX-Location`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<String>,
}

/// A line of source around a stack frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLine {
    /// 1-based line number.
    pub line: u32,
    /// The line's text, without its newline.
    pub text: String,
    /// Whether this is the frame's own line.
    pub highlighted: bool,
}

/// One frame of an error's backtrace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    /// The function, fully qualified.
    pub function: String,
    /// The source file; empty when the frame has none.
    pub file: String,
    /// 1-based line; 0 when the frame has none.
    pub line: u32,
    /// Whether the file is in the application's workspace.
    pub in_workspace: bool,
    /// Lines around [`Self::line`], for workspace frames only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source: Vec<SourceLine>,
}

/// The error a request ended in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorRecord {
    /// The response status.
    pub status: u16,
    /// The error's message, as the dev error overlay shows it.
    pub message: String,
    /// The Problem Details type, when the error set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem_type: Option<String>,
    /// The raw backtrace, when one was captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrace: Option<String>,
    /// The parsed backtrace with source context. Filled in by
    /// `/requests/{id}` only; summaries and events leave it empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<Frame>,
}

/// The short form of a record that `/requests` lists and `request` events
/// carry. [`RequestRecord`] holds the rest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestSummary {
    /// The request's `X-Request-Id`.
    pub id: RequestId,
    /// The server run that served it.
    pub boot: BootId,
    /// Its position in this run.
    pub seq: Seq,
    /// The HTTP method.
    pub method: String,
    /// The path and query, with filtered query values scrubbed.
    pub path: String,
    /// The matched route pattern, e.g. `"/posts/{id}"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// The handler, e.g. `"posts::show"`, when the architecture graph names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handler: Option<String>,
    /// The response status.
    pub status: u16,
    /// Whole-request time to response headers, in milliseconds.
    pub total_ms: f64,
    /// Time spent in SQL, in milliseconds.
    pub db_ms: f64,
    /// How many SQL statements ran, counting dropped ones.
    pub query_count: usize,
    /// The N+1 warning, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n_plus_one: Option<NPlusOne>,
    /// Whether htmx sent the request (`HX-Request: true`).
    pub is_htmx: bool,
    /// The error message, when the request ended in a framework error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// When the record was stored, in Unix milliseconds.
    pub recorded_at_ms: u64,
}

/// Everything the server knows about one request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestRecord {
    /// The fields `/requests` lists.
    #[serde(flatten)]
    pub summary: RequestSummary,
    /// The SQL statements, at most [`MAX_QUERIES_PER_RECORD`].
    pub queries: Vec<QueryRecord>,
    /// Statements beyond [`MAX_QUERIES_PER_RECORD`] that were counted but not
    /// kept.
    #[serde(default)]
    pub queries_dropped: usize,
    /// The htmx headers, for an htmx request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub htmx: Option<HtmxRequest>,
    /// The error, if the request ended in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorRecord>,
    /// The response `Content-Type`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

/// The answer of `/requests`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestsPage {
    /// This server run.
    pub boot: BootId,
    /// The oldest record held, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_seq: Option<Seq>,
    /// The newest record held, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_seq: Option<Seq>,
    /// Records after `since_seq`, oldest first.
    pub records: Vec<RequestSummary>,
    /// Set when records after `since_seq` were evicted before this answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<Gap>,
}

// ── Events ───────────────────────────────────────────────────────────────────

/// A range of sequence numbers the client will never receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    /// The first lost record.
    pub from: Seq,
    /// The last lost record.
    pub to: Seq,
}

/// The first event of every stream: which run the client is talking to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootEvent {
    /// This server run.
    pub boot: BootId,
    /// [`PROTOCOL`] of the server.
    pub protocol: String,
}

/// A request's error, sent just before its `request` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorEvent {
    /// The request's `X-Request-Id`.
    pub id: RequestId,
    /// Its position in this run.
    pub seq: Seq,
    /// The response status.
    pub status: u16,
    /// The error's message.
    pub message: String,
}

/// One compiler error from `autumn dev`, as the build relay reads it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BuildDiagnostic {
    /// The error code, e.g. `"E0425"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The primary message.
    #[serde(default)]
    pub message: String,
    /// The file of the primary span; empty when there is none.
    #[serde(default)]
    pub file: String,
    /// 1-based line of the primary span; 0 when there is none.
    #[serde(default)]
    pub line: u32,
    /// 1-based column of the primary span; 0 when there is none.
    #[serde(default)]
    pub column: u32,
    /// The full rendered diagnostic.
    #[serde(default)]
    pub rendered: String,
}

/// The state of the last `autumn dev` build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildEvent {
    /// The reload-state version `autumn dev` wrote; increases on every build.
    pub version: u64,
    /// Whether the last build passed. A passing build clears the diagnostics.
    pub ok: bool,
    /// Whether the running server is older than the failed build's source.
    #[serde(default)]
    pub stale: bool,
    /// The compiler errors of a failed build.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<BuildDiagnostic>,
}

/// One Server-Sent Event of `/events`. The SSE `event:` field is
/// [`Event::name`]; the `data:` field is the payload's JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// The stream started, or resumed.
    Boot(BootEvent),
    /// A request finished.
    Request(RequestSummary),
    /// A request ended in an error.
    Error(ErrorEvent),
    /// `autumn dev` finished a build.
    Build(BuildEvent),
    /// Records the client asked for were evicted.
    Gap(Gap),
}

impl Event {
    /// The SSE `event:` name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Boot(_) => "boot",
            Self::Request(_) => "request",
            Self::Error(_) => "error",
            Self::Build(_) => "build",
            Self::Gap(_) => "gap",
        }
    }

    /// The SSE `id:` field. Only a `request` event has one: its [`Seq`] is
    /// the cursor a client resumes from with `Last-Event-ID`. An `error`
    /// event comes before the `request` event of the same record, so a
    /// client that drops between them is sent both again.
    #[must_use]
    pub const fn id(&self) -> Option<Seq> {
        match self {
            Self::Request(summary) => Some(summary.seq),
            _ => None,
        }
    }
}

// ── /route ───────────────────────────────────────────────────────────────────

/// How a route is guarded.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AuthPosture {
    /// The handler carries `#[secured]`.
    pub secured: bool,
    /// Roles `#[secured("role")]` requires.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Scopes `#[secured(scopes = [...])]` requires.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// A dynamic policy (`#[authorize]`) guards the route.
    #[serde(default)]
    pub policy: bool,
}

/// What the architecture graph knows about one route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteContext {
    /// The HTTP method.
    pub method: String,
    /// The route pattern.
    pub pattern: String,
    /// The handler, e.g. `"posts::show"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handler: Option<String>,
    /// Where the handler is declared, e.g. `"src/posts.rs:12"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// How the route is guarded; `None` when the graph has no auth facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthPosture>,
    /// Tables the route reads, sorted.
    #[serde(default)]
    pub reads: Vec<String>,
    /// Tables the route writes, sorted.
    #[serde(default)]
    pub writes: Vec<String>,
    /// Where the full graph is served, for the impact list.
    pub impact_link: String,
}

// ── Problems ─────────────────────────────────────────────────────────────────

/// An RFC 7807 Problem Details body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// The problem type URI.
    #[serde(rename = "type")]
    pub kind: String,
    /// A short summary.
    pub title: String,
    /// The HTTP status.
    pub status: u16,
    /// What happened, in this case.
    pub detail: String,
}

// ── Panel messages ───────────────────────────────────────────────────────────

/// The panel's empty-state wording, kept here so the docs and support can
/// search for the exact text.
pub mod messages {
    use super::PROTOCOL_PREFIX;

    /// The page did not come from Autumn.
    pub const NOT_AUTUMN: &str = "This page is not served by Autumn.";

    /// The page came from Autumn outside the dev profile.
    #[must_use]
    pub fn not_dev(autumn_version: &str, profile: &str) -> String {
        format!(
            "Autumn {autumn_version} is running in the \"{profile}\" profile. \
             DevTools data is only served by autumn dev."
        )
    }

    /// The server speaks a major the panel cannot read.
    #[must_use]
    pub fn version_mismatch(server: u32, panel: u32) -> String {
        let fix = if server > panel {
            "Update the extension."
        } else {
            "Update Autumn."
        };
        format!("This app speaks {PROTOCOL_PREFIX}{server}; this extension speaks /{panel}. {fix}")
    }

    /// The server no longer holds a record the browser saw.
    #[must_use]
    pub fn evicted(capacity: usize) -> String {
        format!(
            "Server record no longer held: the dev buffer keeps the last {capacity} \
             requests ([dev] inspector_capacity)."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_id_is_a_26_character_crockford_ulid() {
        let id = BootId::from_parts(1_700_000_000_000, 0x1234_5678_9abc_def0_1234);
        assert_eq!(id.as_str().len(), 26);
        assert!(id.as_str().bytes().all(|b| CROCKFORD.contains(&b)));
        // The first character carries the top 3 bits of a 48-bit time, so it
        // is at most '7' for any time before the year 10889.
        assert!(id.as_str().as_bytes()[0] <= b'7');
    }

    #[test]
    fn boot_ids_sort_by_time() {
        let earlier = BootId::from_parts(1_000, u128::MAX);
        let later = BootId::from_parts(1_001, 0);
        assert!(earlier < later);
    }

    #[test]
    fn boot_id_of_zero_parts_is_all_zeros() {
        assert_eq!(
            BootId::from_parts(0, 0).as_str(),
            "00000000000000000000000000"
        );
    }

    #[test]
    fn parse_major_reads_this_protocol_only() {
        assert_eq!(parse_major(PROTOCOL), Some(PROTOCOL_MAJOR));
        assert_eq!(parse_major("autumn-devtools/12"), Some(12));
        assert_eq!(parse_major("autumn-devtools/"), None);
        assert_eq!(parse_major("autumn-devtools/1.2"), None);
        assert_eq!(parse_major("other/1"), None);
    }

    #[test]
    fn compatibility_supports_the_current_and_previous_major() {
        assert_eq!(compatibility(2, 2), Compatibility::Same);
        assert_eq!(compatibility(1, 2), Compatibility::ServerOneBehind);
        assert_eq!(compatibility(3, 2), Compatibility::UpdateExtension);
        assert_eq!(compatibility(0, 2), Compatibility::UpdateAutumn);
        assert!(compatibility(1, 2).is_supported());
        assert!(!compatibility(3, 2).is_supported());
    }

    #[test]
    fn discovery_round_trips() {
        let d = Discovery {
            version: 1,
            path: BASE_PATH.to_owned(),
            boot: BootId("01JB2K7Q".to_owned()),
        };
        let rendered = d.render();
        assert_eq!(
            rendered,
            "v=1; path=\"/_autumn/devtools\"; boot=\"01JB2K7Q\""
        );
        assert_eq!(Discovery::parse(&rendered), Some(d));
    }

    #[test]
    fn discovery_ignores_unknown_parameters_and_needs_the_known_ones() {
        let parsed = Discovery::parse("v=1; extra=\"x\"; path=\"/p\"; boot=\"b\"");
        assert_eq!(parsed.map(|d| d.path), Some("/p".to_owned()));
        assert_eq!(Discovery::parse("v=1; path=\"/p\""), None);
        assert_eq!(Discovery::parse("v=x; path=\"/p\"; boot=\"b\""), None);
        assert_eq!(Discovery::parse("v=1; path=\"relative\"; boot=\"b\""), None);
    }

    #[test]
    fn only_request_events_carry_an_id() {
        let boot = Event::Boot(BootEvent {
            boot: BootId("b".into()),
            protocol: PROTOCOL.into(),
        });
        assert_eq!(boot.id(), None);
        assert_eq!(boot.name(), "boot");
        let gap = Event::Gap(Gap {
            from: Seq(1),
            to: Seq(2),
        });
        assert_eq!(gap.id(), None);
    }

    #[test]
    fn seq_next_stops_at_the_maximum() {
        assert_eq!(Seq(1).next(), Some(Seq(2)));
        assert_eq!(Seq(u64::MAX).next(), None);
    }

    #[test]
    fn sql_params_parse_both_spellings_only() {
        assert_eq!(" Show ".parse::<SqlParams>(), Ok(SqlParams::Show));
        assert_eq!("hide".parse::<SqlParams>(), Ok(SqlParams::Hide));
        assert!("yes".parse::<SqlParams>().is_err());
        assert_eq!(SqlParams::default(), SqlParams::Hide);
        assert_eq!(SqlParams::Show.as_str(), "show");
    }

    #[test]
    fn version_mismatch_names_the_side_to_upgrade() {
        assert_eq!(
            messages::version_mismatch(2, 1),
            "This app speaks autumn-devtools/2; this extension speaks /1. Update the extension."
        );
        assert!(messages::version_mismatch(1, 3).ends_with("Update Autumn."));
    }
}
