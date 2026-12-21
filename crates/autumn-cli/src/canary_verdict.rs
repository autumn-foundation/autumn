//! `autumn canary verdict` — is the canary slower than stable, by its whole
//! latency distribution rather than one percentile?
//!
//! The command reads two request logs (the stable replica's and the
//! canary's), puts each one's latencies into an
//! [`autumn_sketch::quantiles::DdSketch`] and runs the one-sided
//! Kolmogorov-Smirnov test of [`autumn_sketch::drift`] on them. A canary whose
//! median doubled while its p99 held still fails the test; a canary that got
//! *faster* never does.
//!
//! Each line of a log is one of:
//!
//! - a bare number of milliseconds (`12.5`);
//! - a JSON object with a `duration_ms` field at the top level or under
//!   `fields` (Autumn's access log in JSON format);
//! - a text line with `duration_ms: 12.5` (Autumn's pretty text log format)
//!   or `duration_ms=12.5` (tracing's compact and full formats), with or
//!   without ANSI colours.
//!
//! Blank lines and lines that start with `#` are skipped, and so are the
//! `at …` and `in …` lines the pretty format writes under each event. Any
//! other line is counted as having no latency and reported. Logs are
//! streamed, so memory stays at the size of the two sketches whatever the
//! length of the logs.
//!
//! With `--errors` the lines' `status` fields are counted too, and the canary
//! also fails when it answers `5xx` more often than stable ([`errors`]): a
//! canary that fails fast looks faster, not slower. With `--by-route` as well,
//! each route gets its own error test ([`routes`]).
//!
//! With `--log-families` the `WARN` and `ERROR` events of each log are grouped
//! into families as `autumn logs triage` groups them, and the canary also
//! fails when it logs a family more often per request than stable, or,
//! outside access-logged requests, in more of the minutes both logs cover
//! ([`families`]): a canary can be fast and answer `200` while it swallows an
//! error stable never had, or while its background work fails. Each log is still read once, so a log from a pipe
//! works.
//!
//! Exit codes: `0` the canary is not slower (and, with `--errors`, fails no
//! more requests; with `--log-families`, logs no family more often), `2` it
//! is slower, fails more or logs a family more often than chance allows at
//! the chosen significance, `1` an input could not be read.

use std::collections::HashSet;
use std::fmt::{self, Write as _};
use std::io::BufRead;
use std::path::Path;

use autumn_sketch::drift::{self, Drift};
use autumn_sketch::quantiles::DdSketch;

use crate::logs_triage::{self, TriageConfig, Triager};

pub mod errors;
pub mod families;
pub mod routes;
pub mod watch;

/// The exit code for a canary that is significantly slower, or fails
/// significantly more requests.
pub const EXIT_SLOWER: i32 = 2;

/// Options for `autumn canary verdict`.
#[allow(clippy::struct_excessive_bools)] // independent CLI flags, not a state machine
pub struct VerdictOptions<'a> {
    pub baseline: &'a Path,
    pub candidate: &'a Path,
    /// The false-alarm rate of the one-sided test.
    pub significance: f64,
    /// The relative accuracy of both sketches.
    pub accuracy: f64,
    /// Write the canary rollback flag when the canary is slower.
    pub rollback: bool,
    /// Override the rollback flag path (used in tests).
    pub flag_file: Option<&'a Path>,
    /// Judge each `METHOD route` on its own ([`routes`]).
    pub by_route: bool,
    /// With `by_route`, the fewest requests a route needs on each side to be
    /// tested.
    pub min_requests: u64,
    /// With `by_route`, the most routes kept apart before the rest share one
    /// sketch.
    pub max_routes: usize,
    /// Also test the canary's server error rate against stable's
    /// ([`errors`]). The significance is split over the two tests.
    pub errors: bool,
    /// Also test each `WARN`/`ERROR` log family of the canary against
    /// stable's, per request and, outside requests, per minute
    /// ([`families`]). The significance is split over
    /// the latency, error and family tests.
    pub log_families: bool,
}

/// The latencies read from one log.
#[derive(Debug)]
pub struct Samples {
    /// The latency of every request.
    pub sketch: DdSketch,
    /// The latency of every request that was not a server error (`5xx`): a
    /// line without a status counts as answered.
    pub answered: DdSketch,
    /// Lines that held no latency (not blank, not a comment).
    pub unreadable: u64,
    /// Requests whose line also carried a `status`.
    pub with_status: u64,
    /// Of those, the ones whose status was a server error (`5xx`).
    pub server_errors: u64,
    /// The `request_id` of each access-log record, as
    /// [`logs_triage::request_key`] keys it. Kept only for `--log-families`
    /// ([`SampleReader::access_log_only`]), to tie each warning to a request.
    pub request_ids: HashSet<u64>,
}

/// The outcome of comparing two logs.
#[derive(Debug)]
pub struct Verdict {
    pub baseline: Samples,
    pub candidate: Samples,
    pub drift: Drift,
    pub significance: f64,
    /// The server error test, when asked for.
    pub errors: Option<errors::ErrorTest>,
    /// The log family tests, when asked for.
    pub families: Option<families::FamilyTest>,
    /// Which requests the latency test compared.
    pub latency: LatencyScope,
}

/// Which requests of each log the latency test compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatencyScope {
    /// Every request.
    Every,
    /// Answered requests only: with `--errors`, a `5xx` is judged by the
    /// error test, so how long it took to fail is not also read as a
    /// slowdown. A debug build captures a backtrace for each error, which
    /// makes a `500` far slower than a `200` (#4085).
    Answered,
}

impl Verdict {
    /// The two sketches the latency test compared, stable's then the
    /// canary's.
    #[must_use]
    pub const fn latency_sketches(&self) -> (&DdSketch, &DdSketch) {
        match self.latency {
            LatencyScope::Every => (&self.baseline.sketch, &self.candidate.sketch),
            LatencyScope::Answered => (&self.baseline.answered, &self.candidate.answered),
        }
    }

    /// Whether the canary is slower than chance allows.
    #[must_use]
    pub fn is_slower(&self) -> bool {
        self.drift.is_significant_slowdown(self.significance)
    }

    /// The slowdown a canary drawn from the stable distribution exceeds with
    /// probability `significance`.
    #[must_use]
    pub fn critical(&self) -> f64 {
        self.drift.one_sided_critical_distance(self.significance)
    }

    /// Whether the canary fails more requests than chance allows.
    #[must_use]
    pub fn has_more_errors(&self) -> bool {
        self.errors.is_some_and(|test| test.has_more_errors())
    }

    /// Whether the canary logs a warning or error family more often than
    /// chance allows.
    #[must_use]
    pub fn has_louder_family(&self) -> bool {
        self.families
            .as_ref()
            .is_some_and(families::FamilyTest::has_louder_family)
    }

    /// Whether the canary should be rolled back.
    #[must_use]
    pub fn fails(&self) -> bool {
        self.is_slower() || self.has_more_errors() || self.has_louder_family()
    }

    /// How many groups of tests share the significance: latency, and the
    /// error and log family tests when asked for.
    #[must_use]
    pub fn groups(&self) -> usize {
        1 + usize::from(self.errors.is_some()) + usize::from(self.families.is_some())
    }
}

/// Why a verdict could not be reached.
#[derive(Debug)]
pub enum VerdictError {
    /// A log could not be opened or read.
    Read {
        which: &'static str,
        source: std::io::Error,
    },
    /// A log held no latency at all.
    Empty { which: &'static str },
    /// `--errors` was asked for and a log held no request with a status.
    NoStatus { which: &'static str },
    /// `--log-families` was asked for and a log held more distinct warning
    /// and error templates than are kept, so a family may be missing.
    TooManyTemplates { which: &'static str, max: usize },
    /// `--log-families` was asked for and no access-log record of a log
    /// carried a `request_id`, so no warning can be tied to a request.
    NoRequestIds { which: &'static str },
}

impl fmt::Display for VerdictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { which, source } => write!(f, "cannot read the {which} log: {source}"),
            Self::Empty { which } => write!(
                f,
                "the {which} log holds no latency (expected a number, a JSON line \
                 with `duration_ms`, or a `duration_ms: ` / `duration_ms=` pair per line)"
            ),
            Self::NoStatus { which } => write!(
                f,
                "the {which} log holds no request with a `status` field, so --errors \
                 cannot count its server errors (point it at the access log)"
            ),
            Self::TooManyTemplates { which, max } => write!(
                f,
                "the {which} log holds more than {max} distinct warning and error \
                 templates, so --log-families cannot match its families (run \
                 `autumn logs triage --max-templates` on it to see them)"
            ),
            Self::NoRequestIds { which } => write!(
                f,
                "no access-log record in the {which} log carries a `request_id`, so \
                 --log-families cannot tell a request's warnings from a background \
                 job's (Autumn's JSON log format, the production default, writes it)"
            ),
        }
    }
}

impl std::error::Error for VerdictError {}

/// Reads every latency in `reader` into a sketch of `accuracy`.
///
/// # Errors
///
/// The reader's I/O error.
#[cfg(test)]
pub fn read_samples(reader: impl BufRead, accuracy: f64) -> std::io::Result<Samples> {
    let mut samples = SampleReader::new(accuracy);
    for line in reader.lines() {
        samples.push(&line?);
    }
    Ok(samples.finish())
}

/// Reads a log one line at a time into [`Samples`].
pub struct SampleReader {
    samples: Samples,
    access_log_only: bool,
}

/// One access-log record.
struct AccessRecord {
    request_id: Option<String>,
}

/// The target Autumn's access log writes under.
const ACCESS_LOG_TARGET: &str = "autumn::access";

impl SampleReader {
    /// No samples yet, sketched at `accuracy`.
    #[must_use]
    pub fn new(accuracy: f64) -> Self {
        Self {
            samples: Samples {
                sketch: DdSketch::new(accuracy),
                answered: DdSketch::new(accuracy),
                unreadable: 0,
                with_status: 0,
                server_errors: 0,
                request_ids: HashSet::new(),
            },
            access_log_only: false,
        }
    }

    /// Takes only access-log records as requests, for a full application
    /// log: a line needs a `status` as well as a latency, and a line that
    /// names a target must name the access log's. A slow-query warning or a
    /// retention summary carries `duration_ms` too, and would otherwise
    /// count as a request. Each record's `request_id` is kept
    /// ([`Samples::request_ids`]).
    #[must_use]
    pub const fn access_log_only(mut self) -> Self {
        self.access_log_only = true;
        self
    }

    /// The line as an access-log record, when it is one.
    fn access_record(trimmed: &str) -> Option<AccessRecord> {
        status_code(trimmed)?;
        let (target, request) = if trimmed.starts_with('{') {
            let value = serde_json::from_str::<serde_json::Value>(trimmed).ok();
            let target = value
                .as_ref()
                .and_then(|value| value.get("target")?.as_str().map(str::to_owned));
            (
                target,
                value.as_ref().and_then(logs_triage::json_request_id),
            )
        } else {
            logs_triage::parse_event(trimmed)
                .map_or((None, None), |event| (Some(event.target), event.request))
        };
        target
            .is_none_or(|target| target.is_empty() || target == ACCESS_LOG_TARGET)
            .then_some(AccessRecord {
                request_id: request,
            })
    }

    /// Takes the next line of the log.
    pub fn push(&mut self, line: &str) {
        let samples = &mut self.samples;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || is_pretty_continuation(trimmed) {
            return;
        }
        let latency = latency_ms(trimmed);
        let request = if self.access_log_only && latency.is_some() {
            let Some(record) = Self::access_record(trimmed) else {
                samples.unreadable = samples.unreadable.saturating_add(1);
                return;
            };
            record.request_id
        } else {
            None
        };
        match latency {
            Some(ms) if ms.is_finite() && ms >= 0.0 => {
                if let Some(id) = request {
                    samples.request_ids.insert(logs_triage::request_key(&id));
                }
                samples.sketch.observe(ms);
                let status = status_code(trimmed);
                if let Some(status) = status {
                    samples.with_status = samples.with_status.saturating_add(1);
                    if errors::is_server_error(status) {
                        samples.server_errors = samples.server_errors.saturating_add(1);
                    }
                }
                if !status.is_some_and(errors::is_server_error) {
                    samples.answered.observe(ms);
                }
            }
            _ => samples.unreadable = samples.unreadable.saturating_add(1),
        }
    }

    /// The samples of every line pushed.
    #[must_use]
    pub fn finish(self) -> Samples {
        self.samples
    }
}

/// The HTTP status on one access-log line: a JSON `status` (number or
/// string, top level or under `fields`), or a text `status=` / `status: `.
pub fn status_code(line: &str) -> Option<u16> {
    if line.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        let status = value
            .get("status")
            .or_else(|| value.get("fields")?.get("status"))?;
        let status = status.as_u64().or_else(|| status.as_str()?.parse().ok())?;
        return u16::try_from(status).ok();
    }
    let plain = if line.contains('\u{1b}') {
        std::borrow::Cow::Owned(strip_ansi(line))
    } else {
        std::borrow::Cow::Borrowed(line)
    };
    routes::text_field(&plain, "status")?.parse().ok()
}

/// The `at <file>:<line>` and `in <span>` lines the pretty format writes
/// under each event: part of the event above, not a line of their own.
pub fn is_pretty_continuation(line: &str) -> bool {
    let plain = if line.contains('\u{1b}') {
        std::borrow::Cow::Owned(strip_ansi(line))
    } else {
        std::borrow::Cow::Borrowed(line)
    };
    plain.starts_with("at ") || plain.starts_with("in ")
}

/// The latency in milliseconds on one non-blank line, if it holds one.
pub fn latency_ms(line: &str) -> Option<f64> {
    if let Ok(ms) = line.parse::<f64>() {
        return Some(ms);
    }
    if line.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        return value
            .get("duration_ms")
            .or_else(|| value.get("fields")?.get("duration_ms"))
            .and_then(serde_json::Value::as_f64);
    }
    if line.contains('\u{1b}') {
        return pair_value(&strip_ansi(line));
    }
    pair_value(line)
}

/// The number after a `duration_ms` key that starts a word: `duration_ms=12.5`
/// (the compact and full text formats) or `duration_ms: 12.5` (the pretty
/// format).
fn pair_value(line: &str) -> Option<f64> {
    const KEY: &str = "duration_ms";
    let mut from = 0;
    while let Some(at) = line.get(from..)?.find(KEY) {
        let start = from + at;
        let starts_word = line[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '.'));
        let after = &line[start + KEY.len()..];
        let rest = after.strip_prefix('=').or_else(|| after.strip_prefix(": "));
        if starts_word && let Some(rest) = rest {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ',' || c == '}')
                .unwrap_or(rest.len());
            return rest[..end].trim_matches('"').parse().ok();
        }
        from = start + KEY.len();
    }
    None
}

/// `line` without its ANSI escape sequences (`ESC [ … letter`).
pub fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Compares two sets of samples.
///
/// # Errors
///
/// [`VerdictError::Empty`] when either side has no latency.
pub fn judge(
    baseline: Samples,
    candidate: Samples,
    significance: f64,
) -> Result<Verdict, VerdictError> {
    if baseline.sketch.count() == 0 {
        return Err(VerdictError::Empty { which: "baseline" });
    }
    if candidate.sketch.count() == 0 {
        return Err(VerdictError::Empty { which: "candidate" });
    }
    let drift = drift::compare(&baseline.sketch, &candidate.sketch)
        .ok()
        .flatten()
        .ok_or(VerdictError::Empty { which: "candidate" })?;
    Ok(Verdict {
        baseline,
        candidate,
        drift,
        significance,
        errors: None,
        families: None,
        latency: LatencyScope::Every,
    })
}

/// Compares two sets of samples by latency and by server errors, each test
/// at half of `significance` so the pair keeps its false-alarm rate.
///
/// # Errors
///
/// [`VerdictError::Empty`] when either side has no latency,
/// [`VerdictError::NoStatus`] when either side has no status.
#[cfg(test)]
pub fn judge_with_errors(
    baseline: Samples,
    candidate: Samples,
    significance: f64,
) -> Result<Verdict, VerdictError> {
    with_errors(judge(baseline, candidate, significance / 2.0)?)
}

/// Adds the server error test to `verdict`, at the verdict's significance.
///
/// The latency test then compares answered requests only
/// ([`LatencyScope::Answered`]), so each failed request is judged once, by
/// the error test. When either log has no answered request, the latency test
/// keeps every request.
///
/// # Errors
///
/// [`VerdictError::NoStatus`] when either side has no status.
pub fn with_errors(mut verdict: Verdict) -> Result<Verdict, VerdictError> {
    for (which, samples) in [
        ("baseline", &verdict.baseline),
        ("candidate", &verdict.candidate),
    ] {
        if samples.with_status == 0 {
            return Err(VerdictError::NoStatus { which });
        }
    }
    verdict.errors =
        errors::ErrorTest::compare(&verdict.baseline, &verdict.candidate, verdict.significance);
    if let Ok(Some(drift)) = drift::compare(&verdict.baseline.answered, &verdict.candidate.answered)
    {
        verdict.drift = drift;
        verdict.latency = LatencyScope::Answered;
    }
    Ok(verdict)
}

/// Adds the log family test to `verdict`, at the verdict's significance,
/// with each log's access-logged requests as its exposure. The two logs' warnings
/// and errors are grouped together ([`logs_triage::group_pair`]).
///
/// # Errors
///
/// [`VerdictError::TooManyTemplates`] when either log had templates past the
/// cap, so a family may be missing on either side, and
/// [`VerdictError::NoRequestIds`] when either log's access-log records carry
/// no request id.
pub fn with_log_families(
    mut verdict: Verdict,
    baseline: Triager,
    candidate: Triager,
    similarity: f64,
) -> Result<Verdict, VerdictError> {
    let pair = logs_triage::group_pair(baseline, candidate, similarity);
    for (which, overflow) in [
        ("baseline", pair.overflow[0]),
        ("candidate", pair.overflow[1]),
    ] {
        if overflow > 0 {
            return Err(VerdictError::TooManyTemplates {
                which,
                max: pair.max_templates,
            });
        }
    }
    for (which, samples) in [
        ("baseline", &verdict.baseline),
        ("candidate", &verdict.candidate),
    ] {
        if samples.request_ids.is_empty() {
            return Err(VerdictError::NoRequestIds { which });
        }
    }
    verdict.families = Some(families::FamilyTest::compare(
        &pair,
        [
            &verdict.baseline.request_ids,
            &verdict.candidate.request_ids,
        ],
        verdict.significance,
    ));
    Ok(verdict)
}

/// The human report of a verdict.
#[must_use]
pub fn render(verdict: &Verdict) -> String {
    let mut out = String::new();
    let quantile = |s: &DdSketch, q: f64| s.quantile(q).map_or_else(|| "-".into(), fmt_ms);
    let _ = writeln!(out, "\u{1F342} Canary verdict");
    let _ = writeln!(
        out,
        "   {:<10} {:>10} {:>10} {:>10} {:>10}",
        "", "requests", "p50", "p90", "p99"
    );
    let (stable, canary) = verdict.latency_sketches();
    for (name, s) in [("stable", stable), ("canary", canary)] {
        let _ = writeln!(
            out,
            "   {:<10} {:>10} {:>10} {:>10} {:>10}",
            name,
            s.count(),
            quantile(s, 0.5),
            quantile(s, 0.9),
            quantile(s, 0.99)
        );
    }
    for (name, samples) in [
        ("stable", &verdict.baseline),
        ("canary", &verdict.candidate),
    ] {
        if samples.unreadable > 0 {
            let _ = writeln!(
                out,
                "   ({} line(s) without a latency skipped in the {name} log)",
                samples.unreadable
            );
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "   Slowdown {:.3}  (chance allows {:.3} at significance {})",
        verdict.drift.slowdown(),
        verdict.critical(),
        errors::fmt_significance(verdict.significance)
    );
    let _ = writeln!(out, "   Speedup  {:.3}", verdict.drift.speedup());
    render_latency_scope(verdict, &mut out);
    if let Some(test) = &verdict.errors {
        out.push_str(&test.render());
    }
    if let Some(test) = &verdict.families {
        out.push_str(&test.render());
    }
    if verdict.groups() > 1 {
        #[allow(clippy::cast_precision_loss)]
        let overall = verdict.significance * verdict.groups() as f64;
        let _ = writeln!(
            out,
            "   (each test at significance {}, {} overall)",
            errors::fmt_significance(verdict.significance),
            errors::fmt_significance(overall)
        );
    }
    let _ = writeln!(out);
    render_outcomes(verdict, &mut out);
    out
}

/// Which requests the latency test compared, when that is not plain.
fn render_latency_scope(verdict: &Verdict, out: &mut String) {
    let left_out = |s: &Samples| s.sketch.count().saturating_sub(s.answered.count());
    match (verdict.latency, verdict.errors.is_some()) {
        (LatencyScope::Answered, _) => {
            let _ = writeln!(
                out,
                "   (latencies of answered requests only: {} 5xx left out of stable's, \
                 {} of the canary's; the 5xx test judges them)",
                left_out(&verdict.baseline),
                left_out(&verdict.candidate)
            );
        }
        (LatencyScope::Every, true) => {
            let which = if verdict.candidate.answered.count() == 0 {
                "canary"
            } else {
                "stable"
            };
            let _ = writeln!(
                out,
                "   (the {which} log has no answered request, so the latency test \
                 compares every request)"
            );
        }
        (LatencyScope::Every, false) => {}
    }
}

/// Whether `candidate` answered `5xx` at a higher rate than `baseline`, as
/// `(stable, canary)` rates, when both logs carry statuses.
fn more_5xx(baseline: &Samples, candidate: &Samples) -> Option<(f64, f64)> {
    if baseline.with_status == 0 || candidate.with_status == 0 {
        return None;
    }
    let stable = errors::rate(baseline.server_errors, baseline.with_status);
    let canary = errors::rate(candidate.server_errors, candidate.with_status);
    (canary > stable).then_some((stable, canary))
}

/// The pass or fail line of each test.
fn render_outcomes(verdict: &Verdict, out: &mut String) {
    if let Some(test) = verdict.errors.filter(errors::ErrorTest::has_more_errors) {
        let (stable, canary) = test.rates();
        let _ = writeln!(
            out,
            "   \u{274C} MORE ERRORS: {:.2}% of the canary's requests were 5xx, \
             against {:.2}% of stable's. Roll back.",
            canary * 100.0,
            stable * 100.0
        );
    }
    if verdict.is_slower() {
        let _ = writeln!(
            out,
            "   \u{274C} SLOWER: at some latency, {:.1}% fewer of the canary's \
             requests had finished than stable's. Roll back.",
            verdict.drift.slowdown() * 100.0
        );
        if verdict.errors.is_none()
            && let Some((stable, canary)) = more_5xx(&verdict.baseline, &verdict.candidate)
        {
            let _ = writeln!(
                out,
                "      Note: the canary also answered 5xx more often ({:.2}% against \
                 {:.2}%). A failing request can be slower than an answered one (a \
                 debug build captures a backtrace for each error); pass --errors to \
                 judge failures on their own.",
                canary * 100.0,
                stable * 100.0
            );
        }
    } else {
        let _ = writeln!(
            out,
            "   \u{2705} NOT SLOWER: the canary's latencies are within chance of stable's."
        );
    }
    if verdict.errors.is_some() && !verdict.has_more_errors() {
        let _ = writeln!(
            out,
            "   \u{2705} NO MORE ERRORS: the canary's 5xx rate is within chance of stable's."
        );
    }
    if let Some(test) = &verdict.families {
        if test.has_louder_family() {
            let _ = writeln!(
                out,
                "   \u{274C} LOUDER LOGS: the canary logs these more often than stable \
                 (per request, or per minute outside requests). Roll back."
            );
            out.push_str(&test.render_louder());
        } else {
            let _ = writeln!(
                out,
                "   \u{2705} NO LOUDER LOGS: every warning and error family is within \
                 chance of stable's rate."
            );
        }
    }
}

fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.2}s", ms / 1000.0)
    } else {
        format!("{ms:.1}ms")
    }
}

/// Reads one log once, into its samples and, when `triage` is given, its
/// warning and error templates.
fn read_file(
    path: &Path,
    which: &'static str,
    accuracy: f64,
    triage: Option<TriageConfig>,
) -> Result<(Samples, Option<Triager>), VerdictError> {
    let file = std::fs::File::open(path).map_err(|source| VerdictError::Read { which, source })?;
    read_log(std::io::BufReader::new(file), accuracy, triage)
        .map_err(|source| VerdictError::Read { which, source })
}

/// Reads `reader` once, feeding every line to the latency reader and, when
/// `triage` is given, to a [`Triager`].
///
/// # Errors
///
/// The reader's I/O error.
pub fn read_log(
    reader: impl BufRead,
    accuracy: f64,
    triage: Option<TriageConfig>,
) -> std::io::Result<(Samples, Option<Triager>)> {
    let mut samples = SampleReader::new(accuracy);
    if triage.is_some() {
        samples = samples.access_log_only();
    }
    let mut triager = triage.map(Triager::new);
    for line in reader.lines() {
        let line = line?;
        samples.push(&line);
        if let Some(triager) = &mut triager {
            triager.push(&line);
        }
    }
    Ok((samples.finish(), triager))
}

/// The significance of each group of tests, so the verdict keeps the
/// false-alarm rate the user asked for.
#[allow(clippy::cast_precision_loss)]
fn per_group(opts: &VerdictOptions<'_>) -> f64 {
    let groups = 1 + usize::from(opts.errors) + usize::from(opts.log_families);
    opts.significance / groups as f64
}

/// Reads both logs and reaches a verdict. Returns the process exit code.
#[must_use]
pub fn run(opts: &VerdictOptions<'_>) -> i32 {
    for (option, value) in [
        ("--significance", opts.significance),
        ("--accuracy", opts.accuracy),
    ] {
        if !(value > 0.0 && value < 1.0) {
            eprintln!("\u{274C} {option} must be between 0 and 1 (exclusive), got {value}");
            return 1;
        }
    }
    if opts.by_route {
        return routes::run(opts);
    }
    let triage = opts.log_families.then(|| TriageConfig {
        by_request: true,
        ..TriageConfig::new(logs_triage::Level::Warn)
    });
    let verdict = read_file(opts.baseline, "baseline", opts.accuracy, triage).and_then(
        |(baseline, baseline_triage)| {
            let (candidate, candidate_triage) =
                read_file(opts.candidate, "candidate", opts.accuracy, triage)?;
            let mut verdict = judge(baseline, candidate, per_group(opts))?;
            if opts.errors {
                verdict = with_errors(verdict)?;
            }
            match (baseline_triage, candidate_triage) {
                (Some(base), Some(cand)) => {
                    with_log_families(verdict, base, cand, logs_triage::DEFAULT_SIMILARITY)
                }
                _ => Ok(verdict),
            }
        },
    );
    let verdict = match verdict {
        Ok(verdict) => verdict,
        Err(e) => {
            eprintln!("\u{274C} {e}");
            return 1;
        }
    };
    eprint!("{}", render(&verdict));
    if !verdict.fails() {
        return 0;
    }
    if opts.rollback {
        eprintln!();
        let reason = rollback_reason(&verdict);
        crate::canary::run_rollback(&crate::canary::RollbackOptions {
            reason: Some(&reason),
            requested_by: Some("autumn canary verdict"),
            flag_file: opts.flag_file,
        });
    }
    EXIT_SLOWER
}

/// The reason written into the rollback flag: every test that failed.
fn rollback_reason(verdict: &Verdict) -> String {
    let mut reasons = Vec::new();
    if verdict.is_slower() {
        reasons.push(format!(
            "slowdown {:.3} > {:.3} at significance {}",
            verdict.drift.slowdown(),
            verdict.critical(),
            errors::fmt_significance(verdict.significance)
        ));
    }
    if let Some(test) = verdict.errors.filter(errors::ErrorTest::has_more_errors) {
        let (stable, canary) = test.rates();
        reasons.push(format!(
            "5xx rate {:.2}% vs stable {:.2}% (p {:.1e} < {})",
            canary * 100.0,
            stable * 100.0,
            test.p_value,
            test.significance
        ));
    }
    if let Some(test) = &verdict.families {
        reasons.extend(test.reasons());
    }
    format!("autumn canary verdict: {}", reasons.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(text: &str) -> Samples {
        read_samples(text.as_bytes(), 0.01).unwrap()
    }

    fn numbers(values: impl IntoIterator<Item = f64>) -> String {
        values.into_iter().fold(String::new(), |mut out, v| {
            let _ = writeln!(out, "{v}");
            out
        })
    }

    #[test]
    fn reads_bare_numbers_json_and_text_access_log_lines() {
        let log = "\
# a comment

12.5
{\"timestamp\":\"t\",\"level\":\"INFO\",\"fields\":{\"message\":\"request served\",\"method\":\"GET\",\"route\":\"/\",\"status\":200,\"duration_ms\":40.0}}
{\"duration_ms\":7}
2026-12-01T00:00:00Z  INFO autumn::access: request served method=GET route=/ status=200 duration_ms=3.25 request_id=\"x\"
\u{1b}[2m2026\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[3mduration_ms\u{1b}[0m\u{1b}[2m=\u{1b}[0m9.5 \u{1b}[3mrequest_id\u{1b}[0m
not a latency
{\"status\":200}
";
        let s = samples(log);
        assert_eq!(s.sketch.count(), 5);
        assert_eq!(s.unreadable, 2);
        assert_eq!(s.sketch.min(), Some(3.25));
        assert_eq!(s.sketch.max(), Some(40.0));
    }

    #[test]
    fn reads_the_pretty_format_autumn_logs_in() {
        // Captured from `fmt::layer().pretty()` (the `Pretty` log format in
        // `autumn_web::telemetry`), plain and with ANSI colours. Each event
        // is followed by an `at <file>:<line>` line and a blank line.
        let log = "  2026-12-01T10:46:24.037518Z  INFO autumn::access: request served, \
method: GET, route: \"/items/{id}\", status: 200, duration_ms: 12.5, request_id: \"abc\"
    at src/main.rs:6

  \u{1b}[2m2026-12-01T10:46:24.099957Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[1;32mautumn::access\u{1b}[0m\u{1b}[32m: \u{1b}[32mrequest served, \u{1b}[1;32mmethod\u{1b}[0m\u{1b}[32m: GET, \u{1b}[1;32mroute\u{1b}[0m\u{1b}[32m: \"/items/{id}\", \u{1b}[1;32mstatus\u{1b}[0m\u{1b}[32m: 200, \u{1b}[1;32mduration_ms\u{1b}[0m\u{1b}[32m: 40, \u{1b}[1;32mrequest_id\u{1b}[0m\u{1b}[32m: \"abc\"\u{1b}[0m
    \u{1b}[2;3mat\u{1b}[0m src/main.rs:6
";
        let s = samples(log);
        assert_eq!(s.sketch.count(), 2);
        assert_eq!(s.sketch.min(), Some(12.5));
        assert_eq!(s.sketch.max(), Some(40.0));
        // The `at` lines hold no latency, and are not counted against the log.
        assert_eq!(s.unreadable, 0);
    }

    #[test]
    fn a_full_application_log_counts_only_access_log_records() {
        let log = r#"{"level":"INFO","target":"autumn::access","fields":{"message":"request served","status":200,"duration_ms":12.5}}
{"level":"WARN","target":"autumn_web::db","fields":{"message":"slow database query","route":"GET /","duration_ms":900}}
{"level":"INFO","target":"autumn_web::retention","fields":{"message":"retention sweep","duration_ms":4000}}
{"level":"WARN","target":"autumn_web::webhook","fields":{"message":"delivery failed","status":500,"duration_ms":300}}
{"level":"INFO","fields":{"message":"request served","status":503,"duration_ms":20}}
  2026-12-01T10:46:24.037518Z  INFO autumn::access: request served, method: GET, route: "/", status: 200, duration_ms: 40, request_id: "abc"
  2026-12-01T10:46:24.037518Z  WARN autumn_web::db: slow database query, route: "GET /", duration_ms: 950
  2026-12-01T10:46:24.037518Z  WARN shop::webhooks: upstream failed, status: 502, duration_ms: 70
"#;
        let config = Some(TriageConfig::new(logs_triage::Level::Warn));
        let (s, _) = read_log(log.as_bytes(), 0.01, config).unwrap();
        // The two access lines, and the target-less JSON line with a status.
        assert_eq!(s.sketch.count(), 3);
        assert_eq!(s.sketch.max(), Some(40.0));
        assert_eq!((s.with_status, s.server_errors), (3, 1));
        // Without --log-families every duration still counts, as before.
        let (all, _) = read_log(log.as_bytes(), 0.01, None).unwrap();
        assert_eq!(all.sketch.count(), 8);
    }

    #[test]
    fn a_key_inside_another_word_is_not_the_latency() {
        assert_eq!(latency_ms("db_duration_ms=900 duration_ms=4"), Some(4.0));
        assert_eq!(latency_ms("upstream.duration_ms=900"), None);
        assert_eq!(latency_ms("duration_ms=\"12\""), Some(12.0));
    }

    #[test]
    fn negative_and_non_finite_latencies_are_unreadable() {
        let s = samples("-1\nNaN\ninf\n5\n");
        assert_eq!(s.sketch.count(), 1);
        assert_eq!(s.unreadable, 3);
    }

    #[test]
    fn a_slower_canary_fails_and_a_faster_one_passes() {
        let stable = numbers((1..=2_000).map(f64::from));
        let slow = numbers((1..=2_000).map(|ms| f64::from(ms) * 1.3));
        let fast = numbers((1..=2_000).map(|ms| f64::from(ms) / 1.3));

        let verdict = judge(samples(&stable), samples(&slow), 0.01).unwrap();
        assert!(verdict.is_slower());
        assert!(render(&verdict).contains("SLOWER: at some latency"));

        let verdict = judge(samples(&stable), samples(&fast), 0.01).unwrap();
        assert!(!verdict.is_slower(), "a faster canary must pass");
        assert!(verdict.drift.speedup() > 0.2);
        assert!(render(&verdict).contains("NOT SLOWER"));
    }

    #[test]
    fn a_slower_fast_half_under_an_unchanged_p99_is_caught() {
        // The fast half of requests (0..500 ms) got squeezed up into
        // 250..500 ms; the slow half, and so p99, is untouched.
        let stable: Vec<f64> = (1..=2_000).map(|i| f64::from(i) / 2.0).collect();
        let canary: Vec<f64> = stable
            .iter()
            .map(|&ms| {
                if ms < 500.0 {
                    ms.mul_add(0.5, 250.0)
                } else {
                    ms
                }
            })
            .collect();
        let verdict = judge(
            samples(&numbers(stable.iter().copied())),
            samples(&numbers(canary.iter().copied())),
            0.01,
        )
        .unwrap();
        let p99 = |s: &Samples| s.sketch.quantile(0.99).unwrap();
        assert!((p99(&verdict.baseline) - p99(&verdict.candidate)).abs() < 1e-9);
        assert!(verdict.is_slower());
    }

    #[test]
    fn the_same_traffic_is_not_slower() {
        let log = numbers((1..=500).map(f64::from));
        let verdict = judge(samples(&log), samples(&log), 0.01).unwrap();
        assert!(!verdict.is_slower());
        assert!(verdict.drift.slowdown().abs() < f64::EPSILON);
    }

    #[test]
    fn an_empty_log_has_no_verdict() {
        let full = samples("1\n2\n");
        let err = judge(samples("# nothing\n"), full, 0.01).unwrap_err();
        assert!(matches!(err, VerdictError::Empty { which: "baseline" }));
        let err = judge(samples("1\n"), samples("junk\n"), 0.01).unwrap_err();
        assert!(err.to_string().contains("candidate log holds no latency"));
    }

    #[test]
    fn run_exits_two_and_writes_the_rollback_flag_on_a_slowdown() {
        let tmp = tempfile::TempDir::new().unwrap();
        let stable = tmp.path().join("stable.log");
        let canary = tmp.path().join("canary.log");
        let flag = tmp.path().join("rollback.json");
        std::fs::write(&stable, numbers((1..=1_000).map(f64::from))).unwrap();
        std::fs::write(&canary, numbers((1..=1_000).map(|ms| f64::from(ms) * 2.0))).unwrap();
        let opts = VerdictOptions {
            baseline: &stable,
            candidate: &canary,
            significance: 0.01,
            accuracy: 0.01,
            rollback: true,
            flag_file: Some(&flag),
            by_route: false,
            min_requests: 30,
            max_routes: 64,
            errors: false,
            log_families: false,
        };
        assert_eq!(run(&opts), EXIT_SLOWER);
        let signal = autumn_web::canary::CanaryState::load_rollback_flag(&flag)
            .unwrap()
            .unwrap();
        assert!(signal.reason.unwrap().starts_with("autumn canary verdict"));

        // Swapped, the canary is faster: exit 0, and no new flag.
        std::fs::remove_file(&flag).unwrap();
        let opts = VerdictOptions {
            baseline: &canary,
            candidate: &stable,
            ..opts
        };
        assert_eq!(run(&opts), 0);
        assert!(!flag.exists());
    }

    fn access_log(requests: u32, error_every: Option<u32>, ms: impl Fn(u32) -> f64) -> String {
        (0..requests).fold(String::new(), |mut out, i| {
            let status = match error_every {
                Some(every) if i % every == 0 => 500,
                _ => 200,
            };
            let _ = writeln!(
                out,
                r#"{{"level":"INFO","fields":{{"message":"request served","method":"GET","route":"/","status":{status},"duration_ms":{},"request_id":"{i}"}}}}"#,
                ms(i)
            );
            out
        })
    }

    #[test]
    fn reads_the_status_in_every_log_format() {
        for (line, status) in [
            (r#"{"fields":{"status":503,"duration_ms":1}}"#, Some(503)),
            (r#"{"status":"404","duration_ms":1}"#, Some(404)),
            (
                "INFO request served method=GET status=200 duration_ms=3",
                Some(200),
            ),
            (
                "request served, method: GET, status: 502, duration_ms: 12.5",
                Some(502),
            ),
            (
                "\u{1b}[2mstatus\u{1b}[0m=500 \u{1b}[2mduration_ms\u{1b}[0m=1",
                Some(500),
            ),
            ("12.5", None),
            (r#"{"duration_ms":1}"#, None),
            (r#"{"status":70000,"duration_ms":1}"#, None),
            ("http_status=500 duration_ms=1", None),
        ] {
            assert_eq!(status_code(line), status, "{line}");
        }
        let s = samples(&access_log(100, Some(10), |_| 5.0));
        assert_eq!((s.with_status, s.server_errors), (100, 10));
        // A line without a latency is not a request, whatever its status.
        let s = samples("{\"status\":500}\n12.5\n");
        assert_eq!((s.with_status, s.server_errors, s.unreadable), (0, 0, 1));
    }

    #[test]
    fn a_canary_that_fails_fast_passes_latency_and_fails_errors() {
        let stable = || samples(&access_log(2_000, Some(1_000), |i| f64::from(i % 100 + 10)));
        // A tenth of the canary's requests are 500s answered at once.
        let canary = || {
            samples(&access_log(500, Some(10), |i| {
                if i % 10 == 0 {
                    0.5
                } else {
                    f64::from(i % 100 + 10)
                }
            }))
        };
        let latency_only = judge(stable(), canary(), 0.01).unwrap();
        assert!(!latency_only.fails(), "{}", render(&latency_only));
        assert!(latency_only.errors.is_none());

        let verdict = judge_with_errors(stable(), canary(), 0.01).unwrap();
        assert!(!verdict.is_slower());
        assert!(verdict.has_more_errors());
        assert!(verdict.fails());
        assert!((verdict.significance - 0.005).abs() < f64::EPSILON);
        let text = render(&verdict);
        assert!(
            text.contains(
                "MORE ERRORS: 10.00% of the canary's requests were 5xx, against 0.10% of stable's"
            ),
            "{text}"
        );
        assert!(text.contains("NOT SLOWER"), "{text}");
        assert!(
            text.contains("each test at significance 0.005, 0.01 overall"),
            "{text}"
        );
        assert!(
            rollback_reason(&verdict)
                .starts_with("autumn canary verdict: 5xx rate 10.00% vs stable 0.10%")
        );
    }

    /// A tenth of the canary's requests are 500s that take 17 ms, as a debug
    /// build's do while it captures a backtrace; every other request takes
    /// 0.2 ms on both sides (#4085).
    fn slow_failures() -> (String, String) {
        (
            access_log(2_000, None, |_| 0.2),
            access_log(500, Some(10), |i| if i % 10 == 0 { 17.0 } else { 0.2 }),
        )
    }

    #[test]
    fn with_errors_slow_failures_are_judged_as_failures_not_as_a_slowdown() {
        let (stable, canary) = slow_failures();
        let verdict = judge_with_errors(samples(&stable), samples(&canary), 0.01).unwrap();
        assert_eq!(verdict.latency, LatencyScope::Answered);
        assert!(!verdict.is_slower(), "{}", render(&verdict));
        assert!(verdict.has_more_errors());
        assert_eq!(verdict.latency_sketches().1.count(), 450);
        let text = render(&verdict);
        assert!(text.contains("NOT SLOWER"), "{text}");
        assert!(
            text.contains("latencies of answered requests only: 0 5xx left out of stable's, 50 of the canary's"),
            "{text}"
        );
        let reason = rollback_reason(&verdict);
        assert!(!reason.contains("slowdown"), "{reason}");
    }

    #[test]
    fn without_errors_slow_failures_fail_latency_and_the_report_says_why() {
        let (stable, canary) = slow_failures();
        let verdict = judge(samples(&stable), samples(&canary), 0.01).unwrap();
        assert_eq!(verdict.latency, LatencyScope::Every);
        assert!(verdict.is_slower());
        let text = render(&verdict);
        assert!(
            text.contains("the canary also answered 5xx more often (10.00% against 0.00%)"),
            "{text}"
        );
        assert!(text.contains("--errors"), "{text}");

        // No hint when the canary fails no more often than stable.
        let (stable, _) = slow_failures();
        let slower = access_log(2_000, None, |_| 5.0);
        let text = render(&judge(samples(&stable), samples(&slower), 0.01).unwrap());
        assert!(!text.contains("answered 5xx more often"), "{text}");
    }

    #[test]
    fn with_errors_a_canary_that_answers_nothing_is_still_judged() {
        let stable = access_log(2_000, None, |_| 0.2);
        let canary = access_log(100, Some(1), |_| 17.0);
        let verdict = judge_with_errors(samples(&stable), samples(&canary), 0.01).unwrap();
        // No answered request to compare: the latency test takes every request.
        assert_eq!(verdict.latency, LatencyScope::Every);
        assert!(verdict.has_more_errors());
        assert!(verdict.fails());
        let text = render(&verdict);
        assert!(
            text.contains("the canary log has no answered request"),
            "{text}"
        );
    }

    #[test]
    fn the_same_error_rate_is_not_more_errors() {
        let verdict = judge_with_errors(
            samples(&access_log(2_000, Some(100), |i| f64::from(i % 50))),
            samples(&access_log(500, Some(100), |i| f64::from(i % 50))),
            0.01,
        )
        .unwrap();
        assert!(!verdict.fails());
        assert!(render(&verdict).contains("NO MORE ERRORS"));
    }

    #[test]
    fn slower_and_failing_names_both_in_the_rollback_reason() {
        let verdict = judge_with_errors(
            samples(&access_log(1_000, None, |i| f64::from(i % 100 + 1))),
            samples(&access_log(1_000, Some(5), |i| {
                f64::from(i % 100 + 1) * 3.0
            })),
            0.01,
        )
        .unwrap();
        assert!(verdict.is_slower() && verdict.has_more_errors());
        let reason = rollback_reason(&verdict);
        assert!(
            reason.contains("slowdown") && reason.contains("; 5xx rate"),
            "{reason}"
        );
    }

    #[test]
    fn errors_need_a_status_on_both_sides() {
        let err = judge_with_errors(
            samples("1\n2\n"),
            samples(&access_log(10, None, |_| 1.0)),
            0.01,
        )
        .unwrap_err();
        assert!(matches!(err, VerdictError::NoStatus { which: "baseline" }));
        let err = judge_with_errors(
            samples(&access_log(10, None, |_| 1.0)),
            samples("1\n2\n"),
            0.01,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("candidate log holds no request with a `status`"),
            "{err}"
        );
        let err = judge_with_errors(samples(""), samples("1\n"), 0.01).unwrap_err();
        assert!(matches!(err, VerdictError::Empty { which: "baseline" }));
    }

    #[test]
    fn run_with_errors_exits_two_and_writes_the_rollback_flag() {
        let tmp = tempfile::TempDir::new().unwrap();
        let stable = tmp.path().join("stable.log");
        let canary = tmp.path().join("canary.log");
        let flag = tmp.path().join("rollback.json");
        std::fs::write(
            &stable,
            access_log(1_000, None, |i| f64::from(i % 100 + 10)),
        )
        .unwrap();
        std::fs::write(
            &canary,
            access_log(1_000, Some(4), |i| f64::from(i % 100 + 10)),
        )
        .unwrap();
        let opts = VerdictOptions {
            baseline: &stable,
            candidate: &canary,
            significance: 0.01,
            accuracy: 0.01,
            rollback: true,
            flag_file: Some(&flag),
            by_route: false,
            min_requests: 30,
            max_routes: 64,
            errors: true,
            log_families: false,
        };
        assert_eq!(run(&opts), EXIT_SLOWER);
        let reason = autumn_web::canary::CanaryState::load_rollback_flag(&flag)
            .unwrap()
            .unwrap()
            .reason
            .unwrap();
        assert!(reason.contains("5xx rate 25.00%"), "{reason}");

        // Without --errors the same logs pass, and a log without statuses
        // under --errors cannot be judged.
        std::fs::remove_file(&flag).unwrap();
        assert_eq!(
            run(&VerdictOptions {
                errors: false,
                ..opts
            }),
            0
        );
        assert!(!flag.exists());
        std::fs::write(&stable, "10\n20\n").unwrap();
        assert_eq!(run(&opts), 1);
    }

    /// `requests` access-log lines at stable's latencies, with `warning`
    /// written after every `every`-th request.
    fn app_log(requests: u32, warning: Option<(&str, u32)>) -> String {
        let mut out = access_log(requests, None, |i| f64::from(i % 100 + 10));
        if let Some((line, every)) = warning {
            out = out
                .lines()
                .enumerate()
                .fold(String::new(), |mut acc, (i, request)| {
                    acc.push_str(request);
                    acc.push('\n');
                    if u32::try_from(i).unwrap() % every == 0 {
                        // Logged in request `i`, on its request span.
                        let mut event: serde_json::Value = serde_json::from_str(line).unwrap();
                        event["span"] = serde_json::json!({ "request_id": i.to_string() });
                        acc.push_str(&event.to_string());
                        acc.push('\n');
                    }
                    acc
                });
        }
        out
    }

    const SWALLOWED: &str = r#"{"level":"ERROR","target":"shop::payments","fields":{"message":"webhook signature mismatch, order kept pending"}}"#;
    const POOL: &str =
        r#"{"level":"WARN","target":"autumn_web::db","fields":{"message":"pool checkout slow"}}"#;

    #[test]
    fn run_with_log_families_fails_a_canary_that_logs_a_new_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let stable = tmp.path().join("stable.log");
        let canary = tmp.path().join("canary.log");
        let flag = tmp.path().join("rollback.json");
        // Same latencies, no 5xx anywhere: only the log tells them apart.
        std::fs::write(&stable, app_log(2_000, Some((POOL, 100)))).unwrap();
        std::fs::write(&canary, app_log(500, Some((SWALLOWED, 25)))).unwrap();
        let opts = VerdictOptions {
            baseline: &stable,
            candidate: &canary,
            significance: 0.01,
            accuracy: 0.01,
            rollback: true,
            flag_file: Some(&flag),
            by_route: false,
            min_requests: 30,
            max_routes: 64,
            errors: true,
            log_families: true,
        };
        assert_eq!(run(&opts), EXIT_SLOWER);
        let reason = autumn_web::canary::CanaryState::load_rollback_flag(&flag)
            .unwrap()
            .unwrap()
            .reason
            .unwrap();
        assert!(reason.contains("shop::payments"), "{reason}");
        assert!(!reason.contains("5xx"), "{reason}");

        // Latency and 5xx alone pass the same canary.
        std::fs::remove_file(&flag).unwrap();
        let without = VerdictOptions {
            log_families: false,
            ..opts
        };
        assert_eq!(run(&without), 0);
        assert!(!flag.exists());

        // A canary that logs the pool warning at stable's rate passes.
        std::fs::write(&canary, app_log(500, Some((POOL, 100)))).unwrap();
        assert_eq!(run(&opts), 0);
    }

    #[test]
    fn the_report_names_the_louder_family_and_splits_the_significance() {
        let read = |text: &str| {
            read_log(
                text.as_bytes(),
                0.01,
                Some(TriageConfig {
                    by_request: true,
                    ..TriageConfig::new(logs_triage::Level::Warn)
                }),
            )
            .unwrap()
        };
        let (base, base_triage) = read(&app_log(2_000, Some((POOL, 100))));
        let (cand, cand_triage) = read(&app_log(500, Some((SWALLOWED, 10))));
        assert_eq!((base.sketch.count(), cand.sketch.count()), (2_000, 500));
        let verdict = with_errors(judge(base, cand, 0.01 / 3.0).unwrap()).unwrap();
        let verdict = with_log_families(
            verdict,
            base_triage.unwrap(),
            cand_triage.unwrap(),
            logs_triage::DEFAULT_SIMILARITY,
        )
        .unwrap();
        assert_eq!(verdict.groups(), 3);
        assert!(verdict.fails() && !verdict.is_slower() && !verdict.has_more_errors());
        let report = render(&verdict);
        assert!(report.contains("LOUDER LOGS"), "{report}");
        assert!(
            report.contains("ERROR shop::payments  canary 50, stable never"),
            "{report}"
        );
        assert!(report.contains("0.01 overall"), "{report}");
    }

    #[test]
    fn a_log_past_the_template_cap_cannot_be_matched() {
        let config = TriageConfig {
            max_templates: 1,
            ..TriageConfig::new(logs_triage::Level::Warn)
        };
        let text = app_log(100, Some((POOL, 10))) + SWALLOWED + "\n";
        let (base, base_triage) = read_log(text.as_bytes(), 0.01, Some(config)).unwrap();
        let (cand, cand_triage) = read_log(text.as_bytes(), 0.01, Some(config)).unwrap();
        let err = with_log_families(
            judge(base, cand, 0.01).unwrap(),
            base_triage.unwrap(),
            cand_triage.unwrap(),
            0.7,
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                VerdictError::TooManyTemplates {
                    which: "baseline",
                    max: 1
                }
            ),
            "{err}"
        );
        assert!(err.to_string().contains("more than 1 distinct"));
    }

    /// `requests` access-log records with ids `{side}-0`, … when `ids`,
    /// then `warns` background warnings with no request id.
    fn background_log(side: &str, requests: u32, warns: u32, ids: bool) -> String {
        let mut out = String::new();
        for i in 0..requests {
            let id = if ids {
                format!(r#","request_id":"{side}-{i}""#)
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                r#"{{"level":"INFO","target":"autumn::access","fields":{{"message":"request served","status":200,"duration_ms":0.2{id}}}}}"#
            );
        }
        for _ in 0..warns {
            out.push_str(
                r#"{"level":"WARN","target":"shop::rates","fields":{"message":"exchange rate feed stale, using cached rates"}}"#,
            );
            out.push('\n');
        }
        out
    }

    #[test]
    fn background_warnings_do_not_fail_a_canary_at_a_traffic_split() {
        // Same build, same background warning four times on each replica;
        // the canary took 1 request in 11. Not a regression.
        let tmp = tempfile::TempDir::new().unwrap();
        let stable = tmp.path().join("stable.log");
        let canary = tmp.path().join("canary.log");
        std::fs::write(&stable, background_log("s", 40, 4, true)).unwrap();
        std::fs::write(&canary, background_log("c", 4, 4, true)).unwrap();
        let opts = VerdictOptions {
            baseline: &stable,
            candidate: &canary,
            significance: 0.01,
            accuracy: 0.01,
            rollback: false,
            flag_file: None,
            by_route: false,
            min_requests: 30,
            max_routes: 64,
            errors: false,
            log_families: true,
        };
        assert_eq!(run(&opts), 0);

        let read = |text: String| {
            read_log(
                text.as_bytes(),
                0.01,
                Some(TriageConfig {
                    by_request: true,
                    ..TriageConfig::new(logs_triage::Level::Warn)
                }),
            )
            .unwrap()
        };
        let (base, base_triage) = read(background_log("s", 40, 4, true));
        let (cand, cand_triage) = read(background_log("c", 4, 4, true));
        assert_eq!((base.request_ids.len(), cand.request_ids.len()), (40, 4));
        let verdict = with_log_families(
            judge(base, cand, 0.01).unwrap(),
            base_triage.unwrap(),
            cand_triage.unwrap(),
            0.7,
        )
        .unwrap();
        let report = render(&verdict);
        assert!(
            report.contains("not tested: stable 4 canary 4 outside access-logged requests"),
            "{report}"
        );
    }

    #[test]
    fn log_families_needs_request_ids_on_the_access_log() {
        // Without ids no warning can be tied to a request: refuse (exit 1)
        // rather than count each warning as a request of its own.
        let tmp = tempfile::TempDir::new().unwrap();
        let stable = tmp.path().join("stable.log");
        let canary = tmp.path().join("canary.log");
        std::fs::write(&stable, background_log("s", 40, 4, true)).unwrap();
        std::fs::write(&canary, background_log("c", 4, 4, false)).unwrap();
        let (base, base_triage) = read_file(
            &stable,
            "baseline",
            0.01,
            Some(TriageConfig {
                by_request: true,
                ..TriageConfig::new(logs_triage::Level::Warn)
            }),
        )
        .unwrap();
        let (cand, cand_triage) = read_file(
            &canary,
            "candidate",
            0.01,
            Some(TriageConfig {
                by_request: true,
                ..TriageConfig::new(logs_triage::Level::Warn)
            }),
        )
        .unwrap();
        let err = with_log_families(
            judge(base, cand, 0.01).unwrap(),
            base_triage.unwrap(),
            cand_triage.unwrap(),
            0.7,
        )
        .unwrap_err();
        assert!(
            matches!(err, VerdictError::NoRequestIds { which: "candidate" }),
            "{err}"
        );
        assert!(err.to_string().contains("request_id"), "{err}");
        let opts = VerdictOptions {
            baseline: &stable,
            candidate: &canary,
            significance: 0.01,
            accuracy: 0.01,
            rollback: false,
            flag_file: None,
            by_route: false,
            min_requests: 30,
            max_routes: 64,
            errors: false,
            log_families: true,
        };
        assert_eq!(run(&opts), 1);
    }

    #[test]
    fn access_records_give_their_request_id_in_every_format() {
        let mut reader = SampleReader::new(0.01).access_log_only();
        for line in [
            r#"{"level":"INFO","target":"autumn::access","fields":{"status":200,"duration_ms":1,"request_id":"json-field"}}"#,
            r#"{"level":"INFO","target":"autumn::access","fields":{"status":200,"duration_ms":1},"span":{"request_id":"json-span"}}"#,
            r#"2026-12-01T00:00:00Z  INFO request{request_id="compact"}: autumn::access: request served status=200 duration_ms=3"#,
            // Not access-log records: no id is kept.
            r#"{"level":"WARN","target":"autumn_web::db","fields":{"status":200,"duration_ms":900,"request_id":"slow-query"}}"#,
            r#"{"level":"INFO","target":"autumn::access","fields":{"duration_ms":1,"request_id":"no-status"}}"#,
        ] {
            reader.push(line);
        }
        let samples = reader.finish();
        let expected: HashSet<u64> = ["json-field", "json-span", "compact"]
            .into_iter()
            .map(logs_triage::request_key)
            .collect();
        assert_eq!(samples.request_ids, expected);
        assert_eq!((samples.sketch.count(), samples.unreadable), (3, 2));
    }

    #[cfg(unix)]
    #[test]
    fn run_with_log_families_reads_each_log_once() {
        // A fifo can be read once: a second open would block forever.
        let tmp = tempfile::TempDir::new().unwrap();
        let stable = tmp.path().join("stable.log");
        let canary = tmp.path().join("canary.fifo");
        std::fs::write(&stable, app_log(2_000, Some((POOL, 100)))).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&canary)
            .status()
            .unwrap();
        assert!(made.success());
        let writer_path = canary.clone();
        let writer = std::thread::spawn(move || {
            std::fs::write(writer_path, app_log(500, Some((SWALLOWED, 10)))).unwrap();
        });
        let (done, result) = std::sync::mpsc::channel();
        let (stable_path, canary_path) = (stable, canary);
        std::thread::spawn(move || {
            let code = run(&VerdictOptions {
                baseline: &stable_path,
                candidate: &canary_path,
                significance: 0.01,
                accuracy: 0.01,
                rollback: false,
                flag_file: None,
                by_route: false,
                min_requests: 30,
                max_routes: 64,
                errors: false,
                log_families: true,
            });
            let _ = done.send(code);
        });
        let code = result
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("verdict opened the fifo twice");
        writer.join().unwrap();
        assert_eq!(code, EXIT_SLOWER);
    }

    #[test]
    fn run_exits_one_on_a_missing_log() {
        let tmp = tempfile::TempDir::new().unwrap();
        let missing = tmp.path().join("missing.log");
        let opts = VerdictOptions {
            baseline: &missing,
            candidate: &missing,
            significance: 0.01,
            accuracy: 0.01,
            rollback: false,
            flag_file: None,
            by_route: false,
            min_requests: 30,
            max_routes: 64,
            errors: false,
            log_families: false,
        };
        assert_eq!(run(&opts), 1);
    }

    /// A significance of 0 or NaN made every test pass, so a canary that
    /// answered 500 to every request exited 0; 1 or more failed every test.
    /// Like `canary watch`, the verdict refuses them (exit 1) before reading.
    #[test]
    fn run_refuses_a_significance_or_accuracy_outside_zero_and_one() {
        let tmp = tempfile::TempDir::new().unwrap();
        let stable = tmp.path().join("stable.log");
        let canary = tmp.path().join("canary.log");
        std::fs::write(&stable, access_log(1_000, None, |_| 10.0)).unwrap();
        std::fs::write(&canary, access_log(200, Some(1), |_| 10.0)).unwrap();
        let opts = VerdictOptions {
            baseline: &stable,
            candidate: &canary,
            significance: 0.01,
            accuracy: 0.01,
            rollback: false,
            flag_file: None,
            by_route: false,
            min_requests: 30,
            max_routes: 64,
            errors: true,
            log_families: true,
        };
        assert_eq!(run(&opts), EXIT_SLOWER);
        for significance in [0.0, -0.01, 1.0, 1.5, f64::NAN, f64::INFINITY] {
            assert_eq!(
                run(&VerdictOptions {
                    significance,
                    ..opts
                }),
                1,
                "{significance}"
            );
            let by_route = VerdictOptions {
                significance,
                by_route: true,
                log_families: false,
                ..opts
            };
            assert_eq!(run(&by_route), 1, "{significance} by route");
        }
        for accuracy in [0.0, 1.0, f64::NAN] {
            assert_eq!(run(&VerdictOptions { accuracy, ..opts }), 1, "{accuracy}");
        }
    }
}
