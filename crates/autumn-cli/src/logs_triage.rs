//! `autumn logs triage` — what is going wrong in this log, as a short list
//! of error families instead of ten thousand lines.
//!
//! The command reads an application log, keeps the `WARN` and `ERROR`
//! events (or `ERROR` only, with `--level error`) and groups them:
//!
//! 1. Every word that holds a digit becomes `<*>`, so `user 42 not found`
//!    and `user 7 not found` share the template `user <*> not found`. Ids,
//!    UUIDs, IP addresses, durations and paths with ids in them all fold
//!    this way.
//! 2. Templates of the same level and target whose word sets overlap by at
//!    least `--similarity` (Jaccard, default 0.7) merge into one family, so
//!    `query failed: connection reset by peer` and the same message with
//!    ` (retrying)` on the end are one problem, not two.
//! 3. A `backtrace` field is not part of the template. Its first frame past
//!    the panic machinery is the event's panic site (see [`panic_site`]),
//!    and templates at two different sites never merge: `boom 7` at
//!    `shop::cart` and `boom 7` at `shop::checkout` are two bugs.
//!
//! Families are listed by count, each with its share of the events, its
//! first and last time seen and one example line.
//!
//! With `--baseline <FILE>` (the stable replica's log, or yesterday's), each
//! family is matched against the baseline's families. A family the baseline
//! never had is `NEW`: the error a deploy introduced. That is the question
//! `autumn canary verdict` leaves open: the canary can be as fast as stable
//! and still fail requests stable never failed.
//!
//! Each line of a log is one of:
//!
//! - a JSON object with `level`, `target`, `timestamp` and `fields`
//!   (Autumn's JSON log format; `fields.message` and the other fields form
//!   the text);
//! - a text line whose first word is the level, or whose first word is a
//!   timestamp and second the level (Autumn's pretty format and tracing's
//!   compact and full formats), with or without ANSI colours. Span prefixes
//!   (`request{method=GET uri=/}:`, or a fieldless `request:`) are skipped
//!   to find the target, which follows the span chain (see `choose_target`).
//!
//! Any other line (the `at …` and `in …` lines under a pretty event, stack
//! traces, plain output) is not an event and is skipped. Memory holds one
//! entry per distinct template, at most `--max-templates` (default
//! `DEFAULT_MAX_TEMPLATES`); events of templates past that are counted and
//! reported, not grouped.
//!
//! Exit codes: `0` the log was triaged (and, with a baseline, holds no new
//! family), `2` with a baseline, the log holds a family the baseline does
//! not, `1` an input could not be read, an option is out of range, or (with
//! a baseline) either log had more distinct templates than
//! `--max-templates`, so the comparison is incomplete.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use crate::log_line::LogLine;

mod site;

pub use site::panic_site;
use site::{cut_backtrace, is_backtrace_key};

/// The exit code for a log that holds a family its baseline does not.
pub const EXIT_NEW_FAMILIES: i32 = 2;

/// The word-set overlap at which two templates are one family.
pub const DEFAULT_SIMILARITY: f64 = 0.7;

/// The most distinct templates kept before further ones are only counted.
pub const DEFAULT_MAX_TEMPLATES: usize = 10_000;

/// The longest example shown for a family, in characters.
const EXAMPLE_CHARS: usize = 160;

/// A tracing level, lowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, clap::ValueEnum)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "TRACE" => Some(Self::Trace),
            "DEBUG" => Some(Self::Debug),
            "INFO" => Some(Self::Info),
            "WARN" => Some(Self::Warn),
            "ERROR" => Some(Self::Error),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

/// One log event.
#[derive(Debug)]
pub struct Event {
    pub level: Level,
    /// The module path the event came from, or empty when the line has none.
    pub target: String,
    pub timestamp: Option<String>,
    /// The message and fields, as written, without a backtrace field.
    pub text: String,
    /// Where the event's backtrace says the panic happened (see
    /// [`panic_site`]), when it carries one.
    pub site: Option<String>,
    /// The `request_id` of the request the event was logged in, when the
    /// line carries one (a JSON span or field, or a `request_id=` span
    /// field in text).
    pub request: Option<String>,
}

/// Where in the log an event was.
#[derive(Clone, Debug)]
pub struct Seen {
    /// The 1-based line number.
    pub line: u64,
    pub timestamp: Option<String>,
}

impl std::fmt::Display for Seen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.timestamp {
            Some(timestamp) => write!(f, "{timestamp} (line {})", self.line),
            None => write!(f, "line {}", self.line),
        }
    }
}

/// Events of one problem: templates of one level and target that overlap.
#[derive(Debug)]
pub struct Family {
    pub level: Level,
    pub target: String,
    /// The family's most frequent template.
    pub template: String,
    /// The first line of that template, unmasked.
    pub example: String,
    /// The panic site of the family's events, when their backtraces name one.
    pub site: Option<String>,
    pub count: u64,
    /// How many distinct templates the family holds.
    pub variants: usize,
    pub first: Seen,
    pub last: Seen,
    /// The word set of each template, for matching against a baseline.
    members: Vec<BTreeSet<String>>,
    /// The requests behind the events of each of two logs grouped together
    /// ([`group_pair`]), when counted; a single log counts on side `0`.
    requests: [Requests; 2],
}

/// When the events of one request (or the events with no request) were
/// logged: how many fell in each minute, and how many had no timestamp.
/// Repeated events in one minute share one entry, so an error storm costs
/// one entry per minute, not one per line.
#[derive(Debug, Default, Clone)]
struct Times {
    /// Events per minute since the Unix epoch.
    minutes: HashMap<i64, u64>,
    untimed: u64,
}

impl Times {
    fn add(&mut self, minute: Option<i64>) {
        match minute {
            Some(minute) => *self.minutes.entry(minute).or_default() += 1,
            None => self.untimed += 1,
        }
    }

    fn merge(&mut self, other: Self) {
        for (minute, count) in other.minutes {
            *self.minutes.entry(minute).or_default() += count;
        }
        self.untimed += other.untimed;
    }

    fn events(&self) -> u64 {
        self.minutes.values().sum::<u64>() + self.untimed
    }

    /// Adds the minutes of `window` these events fell in to `hit`, and
    /// returns how many events fell in none of them.
    fn tally(&self, window: Option<Window>, hit: &mut HashSet<u64>) -> u64 {
        let mut untested = self.untimed;
        for (&minute, &count) in &self.minutes {
            match window.and_then(|window| window.index(minute)) {
                Some(index) => {
                    hit.insert(index);
                }
                None => untested += count,
            }
        }
        untested
    }
}

/// The events behind a template or family: by the request they were logged
/// in, when they name one, and when.
#[derive(Debug, Default, Clone)]
struct Requests {
    /// Each request id as [`request_key`] keys it.
    ids: HashMap<u64, Times>,
    /// Events without a request id.
    loose: Times,
}

impl Requests {
    fn add(&mut self, request: Option<&str>, minute: Option<i64>) {
        match request {
            Some(id) => self.ids.entry(request_key(id)).or_default().add(minute),
            None => self.loose.add(minute),
        }
    }

    fn merge(&mut self, other: Self) {
        for (id, times) in other.ids {
            self.ids.entry(id).or_default().merge(times);
        }
        self.loose.merge(other.loose);
    }

    fn split(&self, access: &HashSet<u64>, window: Option<Window>) -> RequestSplit {
        let mut inside = 0_u64;
        let mut outside = self.loose.events();
        let mut minutes = HashSet::new();
        let mut untested = self.loose.tally(window, &mut minutes);
        for (id, times) in &self.ids {
            if access.contains(id) {
                inside += 1;
            } else {
                outside += 1;
                untested += times.tally(window, &mut minutes);
            }
        }
        RequestSplit {
            inside,
            outside,
            minutes: u64::try_from(minutes.len()).unwrap_or(u64::MAX),
            untested,
        }
    }
}

/// A request id as a 64-bit key, so a log's access-log ids cost 8 bytes
/// each. Two ids share a key with odds of about `n² / 2⁶⁵`.
#[must_use]
pub fn request_key(id: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::hash::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

/// A timestamp as whole minutes since the Unix epoch, when it is an RFC 3339
/// instant (`2026-12-18T10:00:00.123Z`).
#[must_use]
pub fn epoch_minute(timestamp: &str) -> Option<i64> {
    timestamp
        .parse::<jiff::Timestamp>()
        .ok()
        .map(|at| at.as_second().div_euclid(60))
}

/// A stretch of wall-clock minutes since the Unix epoch, both ends included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: i64,
    pub end: i64,
}

impl Window {
    /// The window holding `minute` and everything already in `window`.
    #[must_use]
    pub fn widen(window: Option<Self>, minute: i64) -> Self {
        window.map_or(
            Self {
                start: minute,
                end: minute,
            },
            |window| Self {
                start: window.start.min(minute),
                end: window.end.max(minute),
            },
        )
    }

    /// The minutes both windows cover, when they meet.
    #[must_use]
    pub fn overlap(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        let (a, b) = (a?, b?);
        let (start, end) = (a.start.max(b.start), a.end.min(b.end));
        (start <= end).then_some(Self { start, end })
    }

    /// How many minutes the window holds.
    #[must_use]
    pub fn minutes(self) -> u64 {
        u64::try_from(self.end - self.start + 1).unwrap_or(u64::MAX)
    }

    /// Where `minute` falls in the window, from `0`, when it falls in it.
    #[must_use]
    pub fn index(self, minute: i64) -> Option<u64> {
        if (self.start..=self.end).contains(&minute) {
            u64::try_from(minute - self.start).ok()
        } else {
            None
        }
    }
}

/// How the events of a family in one log fall against the log's
/// access-log requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequestSplit {
    /// Access-logged requests that logged the family, each counted once.
    pub inside: u64,
    /// Requests the access log never recorded (an excluded `/actuator`
    /// scrape, say), plus events with no request id at all (a background
    /// job). There is no request count to compare these against.
    pub outside: u64,
    /// The minutes of the window in which an event outside the access log
    /// logged the family, each counted once.
    pub minutes: u64,
    /// Events outside the access log with no timestamp in the window.
    pub untested: u64,
}

impl Family {
    /// How the family's events in each log, `[baseline, candidate]`, fall
    /// against that log's access-logged request ids (as [`request_key`]
    /// keys them) and, outside them, against the minutes of `window`, when
    /// the triage kept request ids ([`TriageConfig::by_request`]). A request
    /// that logged the family ten times counts once, and so does a minute.
    #[must_use]
    pub fn request_sides(
        &self,
        access: [&HashSet<u64>; 2],
        window: Option<Window>,
    ) -> [RequestSplit; 2] {
        [
            self.requests[0].split(access[0], window),
            self.requests[1].split(access[1], window),
        ]
    }
}

/// The families of one log.
#[derive(Debug)]
pub struct Triage {
    pub min_level: Level,
    /// Every line read.
    pub lines: u64,
    /// Events at or above `min_level`.
    pub events: u64,
    /// Events whose template arrived after `max_templates` were kept.
    pub overflow: u64,
    pub max_templates: usize,
    /// By count, then by first seen.
    pub families: Vec<Family>,
}

/// How to group one log.
#[derive(Clone, Copy, Debug)]
pub struct TriageConfig {
    pub min_level: Level,
    pub similarity: f64,
    pub max_templates: usize,
    /// Keep the request id and time of each template's events, and the
    /// span of the log's timestamps, so [`Family::request_sides`] can count
    /// requests and minutes rather than lines.
    pub by_request: bool,
}

impl TriageConfig {
    /// The defaults, keeping events at or above `min_level`.
    #[must_use]
    pub const fn new(min_level: Level) -> Self {
        Self {
            min_level,
            similarity: DEFAULT_SIMILARITY,
            max_templates: DEFAULT_MAX_TEMPLATES,
            by_request: false,
        }
    }
}

/// Options for `autumn logs triage`.
pub struct TriageOptions {
    /// The log to triage. `-` reads standard input.
    pub log: PathBuf,
    /// The log to compare against, when any.
    pub baseline: Option<PathBuf>,
    pub min_level: Level,
    pub similarity: f64,
    /// The most families printed.
    pub top: usize,
    /// The most distinct templates kept per log.
    pub max_templates: usize,
}

/// The event on one line, if it holds one.
#[cfg(test)]
pub fn parse_event(line: &str) -> Option<Event> {
    parse_line(&LogLine::parse(line)?)
}

/// The event on one line, if it holds one.
fn parse_line(line: &LogLine<'_>) -> Option<Event> {
    match line {
        LogLine::Json(value) => parse_json(value.as_ref()?),
        LogLine::Text { plain, .. } => parse_text(plain),
    }
}

/// The level and timestamp of the event on one line: `None` exactly when
/// [`parse_line`] finds no event, without the cost of the event's text.
fn level_and_time<'a>(line: &'a LogLine<'_>) -> Option<(Level, Option<&'a str>)> {
    match line {
        LogLine::Json(value) => {
            let value = value.as_ref()?;
            let timestamp = value.get("timestamp").and_then(serde_json::Value::as_str);
            Some((json_level(value)?, timestamp))
        }
        LogLine::Text { plain, .. } => text_head(plain).map(|(time, level, _)| (level, time)),
    }
}

fn json_level(value: &serde_json::Value) -> Option<Level> {
    Level::parse(value.get("level")?.as_str()?.trim())
}

fn parse_json(value: &serde_json::Value) -> Option<Event> {
    let level = json_level(value)?;
    let field = |key: &str| value.get(key).and_then(serde_json::Value::as_str);
    let mut text = String::new();
    let mut site = None;
    if let Some(fields) = value.get("fields").and_then(serde_json::Value::as_object) {
        if let Some(message) = fields.get("message") {
            text.push_str(&plain(message));
        }
        let mut rest: Vec<_> = fields.iter().filter(|(key, _)| *key != "message").collect();
        rest.sort_by(|a, b| a.0.cmp(b.0));
        for (key, value) in rest {
            if is_backtrace_key(key) {
                site = site.or_else(|| panic_site(&plain(value)));
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            let _ = write!(text, "{key}={}", plain(value));
        }
    }
    Some(Event {
        level,
        target: field("target").unwrap_or_default().to_owned(),
        timestamp: field("timestamp").map(str::to_owned),
        text,
        site,
        request: json_request_id(value).map(str::to_owned),
    })
}

/// A JSON value as text: a string without its quotes, anything else as JSON.
fn plain(value: &serde_json::Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// The timestamp, the level and the rest of a text event's line.
fn text_head(line: &str) -> Option<(Option<&str>, Level, &str)> {
    let (first, rest) = split_word(line);
    if let Some(level) = Level::parse(first) {
        return Some((None, level, rest));
    }
    if !first.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let (second, rest) = split_word(rest);
    Some((Some(first), Level::parse(second)?, rest))
}

/// The event on one text line without ANSI colours, if it holds one.
#[must_use]
pub fn parse_text(line: &str) -> Option<Event> {
    let (timestamp, level, rest) = text_head(line)?;
    let items = prefix_items(rest);
    let (target, end) = choose_target(&items);
    let (text, site) = cut_backtrace(rest[end..].trim());
    Some(Event {
        level,
        target,
        timestamp: timestamp.map(str::to_owned),
        text,
        site,
        request: text_request_id(line),
    })
}

/// The `request_id` of a JSON event: in its current span, in any span of
/// its chain, or among its fields.
#[must_use]
pub fn json_request_id(value: &serde_json::Value) -> Option<&str> {
    fn id(object: &serde_json::Value) -> Option<&str> {
        object.get("request_id")?.as_str()
    }
    value
        .get("span")
        .and_then(id)
        .or_else(|| value.get("spans")?.as_array()?.iter().rev().find_map(id))
        .or_else(|| value.get("fields").and_then(id))
}

/// The value of the first `request_id=` in a text line (tracing's compact
/// and full formats write span fields that way), without quotes.
fn text_request_id(line: &str) -> Option<String> {
    let at = line.find("request_id=")? + "request_id=".len();
    let rest = line[at..].trim_start_matches('"');
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '}' | '"' | ',' | ':'))
        .unwrap_or(rest.len());
    (end > 0).then(|| rest[..end].to_owned())
}

/// The first whitespace-separated word of `text`, and what follows it.
fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim_start();
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    (&text[..end], &text[end..])
}

/// One `name:` or `name{fields}:` item of the prefix before a message.
struct PrefixItem<'a> {
    name: &'a str,
    /// A span with fields (`request{method=GET}:`), never the target.
    has_fields: bool,
    /// Written straight after the item before it, with no space: the next
    /// span of a chain (`request:handler:`).
    joined: bool,
    /// The byte offset just past the item's closing `:`.
    end: usize,
}

/// The target among the prefix items, and the byte offset where the message
/// starts.
///
/// tracing writes the span chain as one word (`a{x=1}:b:`, spaces only
/// inside field values), then a space, the target and `: `. So when the first
/// word holds fields or several spans, the next item is the target. A lone
/// fieldless first word is a span when the next item is a path (`a::b` or
/// `a.b`) and it is not, and otherwise the target (`shop: error: …`). Items
/// after the target are part of the message (`inbound_mail.ses: …`).
fn choose_target(items: &[PrefixItem<'_>]) -> (String, usize) {
    let Some(first) = items.first() else {
        return (String::new(), 0);
    };
    let is_path = |item: &PrefixItem<'_>| item.name.contains("::") || item.name.contains('.');
    let chain = 1 + items.iter().skip(1).take_while(|item| item.joined).count();
    let second = items.get(chain);
    let first_is_span = chain > 1
        || first.has_fields
        || second.is_some_and(|next| is_path(next) && !is_path(first));
    if !first_is_span {
        return (first.name.to_owned(), first.end);
    }
    match second {
        Some(target) if !target.has_fields => (target.name.to_owned(), target.end),
        _ => (String::new(), items[chain - 1].end),
    }
}

/// The items that open `text`: spans (`request{method=GET uri=/}:`, nested
/// as `a{x=1}:b{y=2}:` or written with no fields) and the target
/// (`shop::users:` or `autumn.audit:`), in order, up to the first word that
/// is neither.
fn prefix_items(text: &str) -> Vec<PrefixItem<'_>> {
    let bytes = text.as_bytes();
    let mut items = Vec::new();
    let mut at = 0;
    loop {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let spaced = at > 0 && bytes.get(at - 1).is_some_and(u8::is_ascii_whitespace);
        let start = at;
        // A name: identifier characters joined by `::`.
        loop {
            while bytes
                .get(at)
                .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            {
                at += 1;
            }
            if bytes.get(at..at + 2) == Some(b"::")
                && bytes
                    .get(at + 2)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                at += 2;
            } else {
                break;
            }
        }
        if at == start {
            return items;
        }
        let name = &text[start..at];
        let has_fields = bytes.get(at) == Some(&b'{');
        if has_fields {
            // Braces inside a quoted field value (`{v="}"}`) do not count.
            let mut depth = 0usize;
            let mut quoted = false;
            while let Some(&b) = bytes.get(at) {
                at += 1;
                match b {
                    b'\\' if quoted => at += 1,
                    b'"' => quoted = !quoted,
                    _ if quoted => {}
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if depth != 0 {
                return items;
            }
        }
        // The item ends at a single `:` (not the `::` of a longer path).
        if bytes.get(at) != Some(&b':') || bytes.get(at + 1) == Some(&b':') {
            return items;
        }
        at += 1;
        items.push(PrefixItem {
            name,
            has_fields,
            joined: !items.is_empty() && !spaced,
            end: at,
        });
    }
}

/// `text` with every word that holds a digit replaced by `<*>`. A word is a
/// run of letters, digits, `_` and `-`, so `/users/42/edit` keeps its shape
/// and a UUID folds whole.
#[must_use]
pub fn template(text: &str) -> String {
    fn flush(out: &mut String, word: &mut String) {
        if word.chars().any(|c| c.is_ascii_digit()) {
            out.push_str("<*>");
        } else {
            out.push_str(word);
        }
        word.clear();
    }
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() || c == '_' || c == '-' {
            word.push(c);
        } else {
            flush(&mut out, &mut word);
            out.push(c);
        }
    }
    flush(&mut out, &mut word);
    out
}

/// The set of words in `text`, lowercased, without punctuation or the `<*>`
/// placeholder.
#[must_use]
pub fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// `|a ∩ b| / |a ∪ b|`; two empty sets are the same set.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 1.0;
    }
    a.intersection(b).count() as f64 / union as f64
}

/// One distinct template while the log is read.
struct Tally {
    level: Level,
    target: String,
    site: Option<String>,
    template: String,
    example: String,
    count: u64,
    requests: [Requests; 2],
    first: Seen,
    last: Seen,
}

/// Reads `reader` and groups its events into families.
///
/// # Errors
///
/// The reader's I/O error.
pub fn triage(reader: impl BufRead, config: &TriageConfig) -> std::io::Result<Triage> {
    let mut triager = Triager::new(*config);
    for line in reader.lines() {
        triager.push(&line?);
    }
    Ok(triager.finish())
}

/// Groups a log one line at a time, for a caller that reads the log once for
/// more than one purpose (`autumn canary verdict --log-families`).
pub struct Triager {
    config: TriageConfig,
    index: HashMap<(Level, String, Option<String>, String), usize>,
    tallies: Vec<Tally>,
    lines: u64,
    events: u64,
    overflow: u64,
    /// The first and last timestamp of the log's events at any level, when
    /// `by_request`.
    span: Option<Window>,
}

impl Triager {
    /// An empty triage of `config`.
    #[must_use]
    pub fn new(config: TriageConfig) -> Self {
        Self {
            config,
            index: HashMap::new(),
            tallies: Vec::new(),
            lines: 0,
            events: 0,
            overflow: 0,
            span: None,
        }
    }

    /// Takes the next line of the log.
    pub fn push(&mut self, line: &str) {
        self.push_line(LogLine::parse(line).as_ref());
    }

    /// Takes the next line of the log, or `None` for a line to skip.
    pub fn push_line(&mut self, line: Option<&LogLine<'_>>) {
        self.lines += 1;
        let Some((line, (level, timestamp))) =
            line.and_then(|line| Some((line, level_and_time(line)?)))
        else {
            return;
        };
        let time = if self.config.by_request {
            timestamp.and_then(epoch_minute)
        } else {
            None
        };
        if let Some(time) = time {
            self.span = Some(Window::widen(self.span, time));
        }
        if level < self.config.min_level {
            return;
        }
        let Some(event) = parse_line(line) else {
            return;
        };
        self.events += 1;
        let seen = Seen {
            line: self.lines,
            timestamp: event.timestamp,
        };
        let key = (event.level, event.target, event.site, template(&event.text));
        let request = event.request.as_deref().filter(|_| self.config.by_request);
        if let Some(&at) = self.index.get(&key) {
            let tally = &mut self.tallies[at];
            tally.count += 1;
            if self.config.by_request {
                tally.requests[0].add(request, time);
            }
            tally.last = seen;
        } else if self.tallies.len() < self.config.max_templates {
            self.index.insert(key.clone(), self.tallies.len());
            let mut requests = [Requests::default(), Requests::default()];
            if self.config.by_request {
                requests[0].add(request, time);
            }
            self.tallies.push(Tally {
                level: key.0,
                target: key.1,
                site: key.2,
                template: key.3,
                example: event.text,
                count: 1,
                requests,
                first: seen.clone(),
                last: seen,
            });
        } else {
            self.overflow += 1;
        }
    }

    /// The families of every line pushed.
    #[must_use]
    pub fn finish(self) -> Triage {
        Triage {
            min_level: self.config.min_level,
            lines: self.lines,
            events: self.events,
            overflow: self.overflow,
            max_templates: self.config.max_templates,
            families: group(self.tallies, self.config.similarity),
        }
    }
}

/// The families of two logs grouped together, so both logs share one set
/// of family boundaries and their counts compare family by family.
#[derive(Debug)]
pub struct Pair {
    pub min_level: Level,
    pub max_templates: usize,
    /// Events at or above `min_level`, `[baseline, candidate]`.
    pub events: [u64; 2],
    /// Events whose template was past the cap, `[baseline, candidate]`.
    pub overflow: [u64; 2],
    /// The first and last timestamp of each log, `[baseline, candidate]`,
    /// when the triage kept them ([`TriageConfig::by_request`]).
    pub spans: [Option<Window>; 2],
    /// By total count; [`Family::request_sides`] splits each by log.
    pub families: Vec<Family>,
}

impl Pair {
    /// The time both logs cover, from the first to the last timestamp of
    /// each, when both carry timestamps and the two stretches meet.
    #[must_use]
    pub fn overlap(&self) -> Option<Window> {
        Window::overlap(self.spans[0], self.spans[1])
    }
}

/// Groups the templates of two logs into one set of families.
///
/// Grouping each log on its own and then matching families is not enough
/// to compare counts: the greedy grouping depends on the order templates
/// are met, so the same three templates can form one family in one log and
/// two in the other. Here identical templates are pooled first, grouped
/// once, and each family's events are split back by log.
#[must_use]
pub fn group_pair(baseline: Triager, candidate: Triager, similarity: f64) -> Pair {
    let Triager {
        config,
        mut index,
        mut tallies,
        events: baseline_events,
        overflow: baseline_overflow,
        span: baseline_span,
        ..
    } = baseline;
    for tally in candidate.tallies {
        let key = (
            tally.level,
            tally.target.clone(),
            tally.site.clone(),
            tally.template.clone(),
        );
        let [own, _] = tally.requests;
        if let Some(&at) = index.get(&key) {
            let pooled = &mut tallies[at];
            pooled.count += tally.count;
            pooled.requests[1].merge(own);
        } else {
            index.insert(key, tallies.len());
            tallies.push(Tally {
                requests: [Requests::default(), own],
                ..tally
            });
        }
    }
    Pair {
        min_level: config.min_level,
        max_templates: config.max_templates,
        events: [baseline_events, candidate.events],
        overflow: [baseline_overflow, candidate.overflow],
        spans: [baseline_span, candidate.span],
        families: group(tallies, similarity),
    }
}

/// Merges tallies into families, most frequent template first, so each
/// family is named by its most frequent template.
fn group(mut tallies: Vec<Tally>, similarity: f64) -> Vec<Family> {
    tallies.sort_by(|a, b| b.count.cmp(&a.count).then(a.first.line.cmp(&b.first.line)));
    let mut families: Vec<Family> = Vec::new();
    for tally in tallies {
        let set = words(&tally.template);
        let home = families.iter_mut().find(|family| {
            family.level == tally.level
                && family.target == tally.target
                && same_site(family.site.as_deref(), tally.site.as_deref())
                && family
                    .members
                    .first()
                    .is_some_and(|rep| jaccard(rep, &set) >= similarity)
        });
        if let Some(family) = home {
            family.count += tally.count;
            let [baseline, candidate] = tally.requests;
            family.requests[0].merge(baseline);
            family.requests[1].merge(candidate);
            family.variants += 1;
            family.members.push(set);
            // A family holds at most one known site: once a tally names
            // one, tallies at any other site start their own family.
            if family.site.is_none() {
                family.site = tally.site;
            }
            if tally.first.line < family.first.line {
                family.first = tally.first;
            }
            if tally.last.line > family.last.line {
                family.last = tally.last;
            }
        } else {
            families.push(Family {
                level: tally.level,
                target: tally.target,
                template: tally.template,
                example: tally.example,
                site: tally.site,
                count: tally.count,
                requests: tally.requests,
                variants: 1,
                first: tally.first,
                last: tally.last,
                members: vec![set],
            });
        }
    }
    families.sort_by(|a, b| b.count.cmp(&a.count).then(a.first.line.cmp(&b.first.line)));
    families
}

/// The result of matching a log against its baseline.
#[derive(Debug)]
pub struct Baseline {
    /// For each family of the log, the count of the baseline family it
    /// matches, or `None` when it is new.
    pub seen: Vec<Option<u64>>,
    /// Baseline events whose template was past the cap and not grouped.
    pub overflow: u64,
}

impl Baseline {
    /// The families of the log the baseline lacks.
    #[must_use]
    pub fn new_families(&self) -> usize {
        self.seen.iter().filter(|count| count.is_none()).count()
    }
}

/// `true` when either log has events that were not grouped, so a family may
/// be missing on either side and the comparison cannot be trusted.
#[must_use]
pub const fn is_incomplete(triage: &Triage, baseline: &Baseline) -> bool {
    triage.overflow > 0 || baseline.overflow > 0
}

/// `false` only when both events name a panic site and the sites differ. A
/// log written without `RUST_BACKTRACE` names none, so its panics are matched
/// by their words alone.
fn same_site(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// For each family of `candidate`, the count of the baseline family it
/// matches, or `None` when the baseline has no family of the same level,
/// target and panic site (see `same_site`) with a template that overlaps
/// one of its templates by at least `similarity`.
#[must_use]
pub fn compare(candidate: &Triage, baseline: &Triage, similarity: f64) -> Vec<Option<u64>> {
    candidate
        .families
        .iter()
        .map(|family| {
            baseline
                .families
                .iter()
                .filter(|base| {
                    base.level == family.level
                        && base.target == family.target
                        && same_site(base.site.as_deref(), family.site.as_deref())
                })
                .filter_map(|base| {
                    let best = family
                        .members
                        .iter()
                        .flat_map(|mine| base.members.iter().map(|theirs| jaccard(mine, theirs)))
                        .fold(0.0_f64, f64::max);
                    (best >= similarity).then_some((best, base.count))
                })
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, count)| count)
        })
        .collect()
}

/// The human report of a triage, with the baseline counts of
/// [`compare`] when there is a baseline.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn render(triage: &Triage, baseline: Option<&Baseline>, source: &str, top: usize) -> String {
    let levels = if triage.min_level >= Level::Error {
        "ERROR".to_owned()
    } else if triage.min_level == Level::Warn {
        "WARN or ERROR".to_owned()
    } else {
        format!("{} or higher", triage.min_level.as_str())
    };
    let mut out = String::new();
    if triage.events == 0 {
        let _ = writeln!(
            out,
            "{source}: no {levels} event in {} lines.",
            triage.lines
        );
        return out;
    }
    let families = triage.families.len();
    let _ = writeln!(
        out,
        "{source}: {families} {} in {} {levels} events ({} lines read)\n",
        plural(families, "family", "families"),
        triage.events,
        triage.lines
    );
    for (rank, family) in triage.families.iter().take(top).enumerate() {
        let share = family.count as f64 * 100.0 / triage.events as f64;
        let target = if family.target.is_empty() {
            "-"
        } else {
            &family.target
        };
        let _ = write!(
            out,
            "{:>3}. {:<5}  {target}  x{}  ({share:.1}%)",
            rank + 1,
            family.level.as_str(),
            family.count
        );
        match baseline.and_then(|baseline| baseline.seen.get(rank)) {
            Some(None) => out.push_str("  NEW"),
            Some(Some(count)) => {
                let _ = write!(out, "  baseline {count}");
            }
            None => {}
        }
        out.push('\n');
        let _ = writeln!(out, "     {}", family.template);
        if let Some(site) = &family.site {
            let _ = writeln!(out, "     at {site}");
        }
        if family.example != family.template {
            let _ = writeln!(out, "     e.g. {}", shorten(&family.example));
        }
        let _ = write!(out, "     first {}, last {}", family.first, family.last);
        if family.variants > 1 {
            let _ = write!(out, "; {} variants", family.variants);
        }
        out.push_str("\n\n");
    }
    if families > top {
        let more = families - top;
        let _ = writeln!(
            out,
            "... and {more} more {} (raise --top to see them)",
            plural(more, "family", "families")
        );
    }
    if triage.overflow > 0 {
        let _ = writeln!(
            out,
            "{} events were not grouped: the log has more than {} distinct templates.",
            triage.overflow, triage.max_templates
        );
    }
    if let Some(baseline) = baseline {
        if baseline.overflow > 0 {
            let _ = writeln!(
                out,
                "{} baseline events were not grouped: the baseline has more than {} distinct templates.",
                baseline.overflow, triage.max_templates
            );
        }
        let new = baseline.new_families();
        if is_incomplete(triage, baseline) {
            out.push_str(
                "Verdict: incomplete. A log was past --max-templates, so a family may be missing \
                 on either side; raise --max-templates.\n",
            );
        } else if new == 0 {
            out.push_str("Verdict: no new family; every family is in the baseline.\n");
        } else {
            let _ = writeln!(
                out,
                "Verdict: {new} new {} not in the baseline.",
                plural(new, "family", "families")
            );
        }
    }
    out
}

const fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

fn shorten(text: &str) -> String {
    if text.chars().count() <= EXAMPLE_CHARS {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(EXAMPLE_CHARS).collect();
    short.push('…');
    short
}

/// A log or baseline that could not be read.
#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("cannot read standard input: {0}")]
    Stdin(#[source] std::io::Error),
    #[error("cannot read the log {source_name}: {error}")]
    File {
        source_name: String,
        #[source]
        error: std::io::Error,
    },
}

fn read(path: &Path, config: &TriageConfig) -> Result<(String, Triage), ReadError> {
    if path == Path::new("-") {
        let triage = triage(std::io::stdin().lock(), config).map_err(ReadError::Stdin)?;
        return Ok(("standard input".to_owned(), triage));
    }
    let source = path.display().to_string();
    let triage = std::fs::File::open(path)
        .and_then(|file| triage(std::io::BufReader::new(file), config))
        .map_err(|error| ReadError::File {
            source_name: source.clone(),
            error,
        })?;
    Ok((source, triage))
}

/// Runs `autumn logs triage` and returns its exit code.
#[must_use]
pub fn run(opts: &TriageOptions) -> i32 {
    if !(0.0..=1.0).contains(&opts.similarity) {
        eprintln!(
            "Error: --similarity must be between 0 and 1, got {}",
            opts.similarity
        );
        return 1;
    }
    if opts.log == Path::new("-") && opts.baseline.as_deref() == Some(Path::new("-")) {
        eprintln!("Error: the log and the baseline cannot both be standard input");
        return 1;
    }
    let config = TriageConfig {
        similarity: opts.similarity,
        max_templates: opts.max_templates,
        ..TriageConfig::new(opts.min_level)
    };
    let (source, candidate) = match read(&opts.log, &config) {
        Ok(read) => read,
        Err(e) => {
            eprintln!("Error: {e}");
            return 1;
        }
    };
    let Some(baseline_path) = &opts.baseline else {
        print!("{}", render(&candidate, None, &source, opts.top));
        return 0;
    };
    let baseline = match read(baseline_path, &config) {
        Ok((_, baseline)) => baseline,
        Err(e) => {
            eprintln!("Error: {e}");
            return 1;
        }
    };
    let matched = Baseline {
        seen: compare(&candidate, &baseline, opts.similarity),
        overflow: baseline.overflow,
    };
    print!("{}", render(&candidate, Some(&matched), &source, opts.top));
    if is_incomplete(&candidate, &matched) {
        1
    } else if matched.new_families() > 0 {
        EXIT_NEW_FAMILIES
    } else {
        0
    }
}

#[cfg(test)]
mod tests;
