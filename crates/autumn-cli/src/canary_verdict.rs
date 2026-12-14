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
//! Exit codes: `0` the canary is not slower (and, with `--errors`, fails no
//! more requests), `2` it is slower or fails more than chance allows at the
//! chosen significance, `1` an input could not be read.

use std::fmt::{self, Write as _};
use std::io::BufRead;
use std::path::Path;

use autumn_sketch::drift::{self, Drift};
use autumn_sketch::quantiles::DdSketch;

pub mod errors;
pub mod routes;
pub mod watch;

/// The exit code for a canary that is significantly slower, or fails
/// significantly more requests.
pub const EXIT_SLOWER: i32 = 2;

/// Options for `autumn canary verdict`.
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
}

/// The latencies read from one log.
#[derive(Debug)]
pub struct Samples {
    pub sketch: DdSketch,
    /// Lines that held no latency (not blank, not a comment).
    pub unreadable: u64,
    /// Requests whose line also carried a `status`.
    pub with_status: u64,
    /// Of those, the ones whose status was a server error (`5xx`).
    pub server_errors: u64,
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
}

impl Verdict {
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

    /// Whether the canary should be rolled back.
    #[must_use]
    pub fn fails(&self) -> bool {
        self.is_slower() || self.has_more_errors()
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
        }
    }
}

impl std::error::Error for VerdictError {}

/// Reads every latency in `reader` into a sketch of `accuracy`.
///
/// # Errors
///
/// The reader's I/O error.
pub fn read_samples(reader: impl BufRead, accuracy: f64) -> std::io::Result<Samples> {
    let mut sketch = DdSketch::new(accuracy);
    let mut unreadable = 0u64;
    let mut with_status = 0u64;
    let mut server_errors = 0u64;
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if is_pretty_continuation(trimmed) {
            continue;
        }
        match latency_ms(trimmed) {
            Some(ms) if ms.is_finite() && ms >= 0.0 => {
                sketch.observe(ms);
                if let Some(status) = status_code(trimmed) {
                    with_status = with_status.saturating_add(1);
                    if errors::is_server_error(status) {
                        server_errors = server_errors.saturating_add(1);
                    }
                }
            }
            _ => unreadable = unreadable.saturating_add(1),
        }
    }
    Ok(Samples {
        sketch,
        unreadable,
        with_status,
        server_errors,
    })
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
    })
}

/// Compares two sets of samples by latency and by server errors, each test
/// at half of `significance` so the pair keeps its false-alarm rate.
///
/// # Errors
///
/// [`VerdictError::Empty`] when either side has no latency,
/// [`VerdictError::NoStatus`] when either side has no status.
pub fn judge_with_errors(
    baseline: Samples,
    candidate: Samples,
    significance: f64,
) -> Result<Verdict, VerdictError> {
    let half = significance / 2.0;
    let mut verdict = judge(baseline, candidate, half)?;
    for (which, samples) in [
        ("baseline", &verdict.baseline),
        ("candidate", &verdict.candidate),
    ] {
        if samples.with_status == 0 {
            return Err(VerdictError::NoStatus { which });
        }
    }
    verdict.errors = errors::ErrorTest::compare(&verdict.baseline, &verdict.candidate, half);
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
    for (name, samples) in [
        ("stable", &verdict.baseline),
        ("canary", &verdict.candidate),
    ] {
        let s = &samples.sketch;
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
        verdict.significance
    );
    let _ = writeln!(out, "   Speedup  {:.3}", verdict.drift.speedup());
    if let Some(test) = &verdict.errors {
        out.push_str(&test.render());
        let _ = writeln!(
            out,
            "   (each test at significance {}, {} overall)",
            verdict.significance,
            verdict.significance * 2.0
        );
    }
    let _ = writeln!(out);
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
    out
}

fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.2}s", ms / 1000.0)
    } else {
        format!("{ms:.1}ms")
    }
}

fn read_file(path: &Path, which: &'static str, accuracy: f64) -> Result<Samples, VerdictError> {
    let file = std::fs::File::open(path).map_err(|source| VerdictError::Read { which, source })?;
    read_samples(std::io::BufReader::new(file), accuracy)
        .map_err(|source| VerdictError::Read { which, source })
}

/// Reads both logs and reaches a verdict. Returns the process exit code.
#[must_use]
pub fn run(opts: &VerdictOptions<'_>) -> i32 {
    if opts.by_route {
        return routes::run(opts);
    }
    let verdict = read_file(opts.baseline, "baseline", opts.accuracy).and_then(|baseline| {
        let candidate = read_file(opts.candidate, "candidate", opts.accuracy)?;
        if opts.errors {
            judge_with_errors(baseline, candidate, opts.significance)
        } else {
            judge(baseline, candidate, opts.significance)
        }
    });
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
            verdict.significance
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
                r#"{{"level":"INFO","fields":{{"message":"request served","method":"GET","route":"/","status":{status},"duration_ms":{}}}}}"#,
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
        };
        assert_eq!(run(&opts), 1);
    }
}
