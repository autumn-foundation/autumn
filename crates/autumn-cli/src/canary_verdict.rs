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
//! Exit codes: `0` the canary is not slower, `2` it is slower than chance
//! allows at the chosen significance, `1` an input could not be read.

use std::fmt::{self, Write as _};
use std::io::BufRead;
use std::path::Path;

use autumn_sketch::drift::{self, Drift};
use autumn_sketch::quantiles::DdSketch;

pub mod routes;

/// The exit code for a canary that is significantly slower.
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
}

/// The latencies read from one log.
#[derive(Debug)]
pub struct Samples {
    pub sketch: DdSketch,
    /// Lines that held no latency (not blank, not a comment).
    pub unreadable: u64,
}

/// The outcome of comparing two logs.
#[derive(Debug)]
pub struct Verdict {
    pub baseline: Samples,
    pub candidate: Samples,
    pub drift: Drift,
    pub significance: f64,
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
            Some(ms) if ms.is_finite() && ms >= 0.0 => sketch.observe(ms),
            _ => unreadable = unreadable.saturating_add(1),
        }
    }
    Ok(Samples { sketch, unreadable })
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
    })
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
    let _ = writeln!(out);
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
        judge(baseline, candidate, opts.significance)
    });
    let verdict = match verdict {
        Ok(verdict) => verdict,
        Err(e) => {
            eprintln!("\u{274C} {e}");
            return 1;
        }
    };
    eprint!("{}", render(&verdict));
    if !verdict.is_slower() {
        return 0;
    }
    if opts.rollback {
        eprintln!();
        let reason = format!(
            "autumn canary verdict: slowdown {:.3} > {:.3} at significance {}",
            verdict.drift.slowdown(),
            verdict.critical(),
            verdict.significance
        );
        crate::canary::run_rollback(&crate::canary::RollbackOptions {
            reason: Some(&reason),
            requested_by: Some("autumn canary verdict"),
            flag_file: opts.flag_file,
        });
    }
    EXIT_SLOWER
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
        };
        assert_eq!(run(&opts), 1);
    }
}
