//! `autumn canary verdict --by-route`: which route got slower?
//!
//! The whole-log test of the parent module answers "is the canary slower?"
//! over every request together. A route that carries 2% of the traffic can
//! get ten times slower and still move the whole distribution by less than
//! chance allows. Judged on its own, the same route fails at once.
//!
//! This mode keeps one [`DdSketch`] per `METHOD route` (the `method` and
//! `route` fields of Autumn's access log, which holds the matched route
//! pattern such as `/items/{id}`, so the number of keys is bounded by the
//! route table), plus one over every request. Each key with at least
//! `min_requests` on both sides is tested with the same one-sided
//! Kolmogorov-Smirnov test as the whole log.
//!
//! Testing many routes at one significance would call some route slower by
//! chance alone. The significance is split evenly over every key judged (the
//! Bonferroni correction), so the chance that *any* key is called slower when
//! none is stays at or below the `--significance` asked for.
//!
//! Memory stays bounded on a log of raw paths too: past `max_routes` keys,
//! new keys share one `(other routes)` sketch. The candidate log is read
//! with the baseline's set of kept keys, so `(other routes)` holds the same
//! routes on both sides.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::BufRead;
use std::path::Path;

use autumn_sketch::drift::{self, Drift};
use autumn_sketch::quantiles::DdSketch;

use super::{VerdictError, VerdictOptions, fmt_ms, is_pretty_continuation, latency_ms, strip_ansi};

/// The key of a latency line that names no route (a bare number, or a log
/// line without a `route` field).
pub const UNLABELED: &str = "(no route)";
/// The key shared by every route past `max_routes`.
pub const OTHER: &str = "(other routes)";
/// The key of the sketch over every request in the log.
pub const ALL: &str = "(all routes)";

/// The latencies of one log, by route.
#[derive(Debug)]
pub struct RouteSamples {
    /// One sketch per `METHOD route` key, plus [`UNLABELED`] and [`OTHER`]
    /// when any line fell there.
    pub routes: BTreeMap<String, DdSketch>,
    /// Every latency of the log.
    pub all: DdSketch,
    /// Lines that held no latency (not blank, not a comment).
    pub unreadable: u64,
}

/// Reads every latency in `reader` into a sketch per route, keeping at most
/// `max_routes` named keys.
///
/// With `shared` (the baseline, when reading the candidate), a key is kept
/// only where the baseline would have kept it too: a key the baseline kept,
/// or a new key while the baseline never overflowed and there is room. Every
/// other key goes to [`OTHER`], so both sides map a route the same way.
///
/// # Errors
///
/// The reader's I/O error.
pub fn read_route_samples(
    reader: impl BufRead,
    accuracy: f64,
    max_routes: usize,
    shared: Option<&RouteSamples>,
) -> std::io::Result<RouteSamples> {
    let shared_overflowed = shared.is_some_and(|shared| shared.routes.contains_key(OTHER));
    let mut samples = RouteSamples {
        routes: BTreeMap::new(),
        all: DdSketch::new(accuracy),
        unreadable: 0,
    };
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || is_pretty_continuation(trimmed) {
            continue;
        }
        let Some(ms) = latency_ms(trimmed).filter(|ms| ms.is_finite() && *ms >= 0.0) else {
            samples.unreadable = samples.unreadable.saturating_add(1);
            continue;
        };
        let key = route_key(trimmed).unwrap_or_else(|| UNLABELED.to_owned());
        let named = samples
            .routes
            .keys()
            .filter(|k| k.as_str() != UNLABELED && k.as_str() != OTHER)
            .count();
        let kept = key == UNLABELED
            || samples.routes.contains_key(&key)
            || shared.map_or(named < max_routes, |shared| {
                shared.routes.contains_key(&key) || (!shared_overflowed && named < max_routes)
            });
        let key = if kept { key } else { OTHER.to_owned() };
        samples
            .routes
            .entry(key)
            .or_insert_with(|| DdSketch::new(accuracy))
            .observe(ms);
        samples.all.observe(ms);
    }
    Ok(samples)
}

/// `METHOD route` (or `route` alone) for one log line, if it names a route.
fn route_key(line: &str) -> Option<String> {
    let (method, route) = if line.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        let field = |name: &str| {
            value
                .get(name)
                .or_else(|| value.get("fields")?.get(name))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        (field("method"), field("route")?)
    } else {
        let plain = if line.contains('\u{1b}') {
            std::borrow::Cow::Owned(strip_ansi(line))
        } else {
            std::borrow::Cow::Borrowed(line)
        };
        (
            text_field(&plain, "method").map(str::to_owned),
            text_field(&plain, "route")?.to_owned(),
        )
    };
    Some(match method {
        Some(method) => format!("{method} {route}"),
        None => route,
    })
}

/// The value after a `key=` or `key: ` that starts a word, without quotes.
pub fn text_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(at) = line.get(from..)?.find(key) {
        let start = from + at;
        let starts_word = line[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '.'));
        let after = &line[start + key.len()..];
        let rest = after.strip_prefix('=').or_else(|| after.strip_prefix(": "));
        if starts_word && let Some(rest) = rest {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ',')
                .unwrap_or(rest.len());
            let value = rest[..end].trim_matches('"');
            return (!value.is_empty()).then_some(value);
        }
        from = start + key.len();
    }
    None
}

/// What the test said about one key.
#[derive(Debug)]
pub enum RouteOutcome {
    /// Both sides had enough requests to test.
    Judged {
        drift: Drift,
        /// Slower than chance allows at the per-key significance.
        slower: bool,
        /// The slowdown chance allows at the per-key significance.
        critical: f64,
    },
    /// One side had fewer than `min_requests`: not tested.
    TooFew,
}

/// One row of the report.
#[derive(Debug)]
pub struct RouteVerdict {
    pub route: String,
    pub baseline: DdSketch,
    pub candidate: DdSketch,
    pub outcome: RouteOutcome,
}

impl RouteVerdict {
    const fn is_slower(&self) -> bool {
        matches!(self.outcome, RouteOutcome::Judged { slower: true, .. })
    }

    const fn slowdown(&self) -> f64 {
        match &self.outcome {
            RouteOutcome::Judged { drift, .. } => drift.slowdown(),
            RouteOutcome::TooFew => -1.0,
        }
    }
}

/// The verdict on every key.
#[derive(Debug)]
pub struct RouteReport {
    /// Slower keys first, then judged keys by slowdown, then untested keys.
    pub rows: Vec<RouteVerdict>,
    /// The family-wise significance asked for.
    pub significance: f64,
    /// The significance each judged key was tested at.
    pub per_route_significance: f64,
    pub min_requests: u64,
    pub unreadable: (u64, u64),
}

impl RouteReport {
    /// Whether any key is slower than chance allows.
    #[must_use]
    pub fn is_slower(&self) -> bool {
        self.rows.iter().any(RouteVerdict::is_slower)
    }

    /// The number of keys tested.
    #[must_use]
    pub fn judged(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| matches!(row.outcome, RouteOutcome::Judged { .. }))
            .count()
    }
}

/// Tests every key with enough requests on both sides, at `significance`
/// split evenly over the keys tested. [`ALL`] is one of the keys.
///
/// # Errors
///
/// [`VerdictError::Empty`] when either log has no latency.
pub fn judge_routes(
    baseline: RouteSamples,
    candidate: RouteSamples,
    significance: f64,
    min_requests: u64,
) -> Result<RouteReport, VerdictError> {
    if baseline.all.count() == 0 {
        return Err(VerdictError::Empty { which: "baseline" });
    }
    if candidate.all.count() == 0 {
        return Err(VerdictError::Empty { which: "candidate" });
    }
    let unreadable = (baseline.unreadable, candidate.unreadable);
    let empty = emptied(&baseline.all);

    let mut pairs: Vec<(String, DdSketch, DdSketch)> = Vec::new();
    let keys: BTreeSet<String> = baseline
        .routes
        .keys()
        .chain(candidate.routes.keys())
        .cloned()
        .collect();
    let (mut base_routes, mut cand_routes) = (baseline.routes, candidate.routes);
    for key in keys {
        let b = base_routes.remove(&key).unwrap_or_else(|| empty.clone());
        let c = cand_routes.remove(&key).unwrap_or_else(|| empty.clone());
        pairs.push((key, b, c));
    }
    // A log with a single key adds nothing over the whole-log row.
    if pairs.len() > 1 {
        pairs.insert(0, (ALL.to_owned(), baseline.all, candidate.all));
    }

    let enough =
        |b: &DdSketch, c: &DdSketch| b.count() >= min_requests && c.count() >= min_requests;
    let judged = pairs.iter().filter(|(_, b, c)| enough(b, c)).count().max(1);
    #[allow(
        clippy::cast_precision_loss,
        reason = "the number of routes is far below 2^53"
    )]
    let per_route_significance = significance / judged as f64;

    let mut rows: Vec<RouteVerdict> = pairs
        .into_iter()
        .map(|(route, b, c)| {
            let outcome = if enough(&b, &c) {
                drift::compare(&b, &c)
                    .ok()
                    .flatten()
                    .map_or(RouteOutcome::TooFew, |drift| RouteOutcome::Judged {
                        slower: drift.is_significant_slowdown(per_route_significance),
                        critical: drift.one_sided_critical_distance(per_route_significance),
                        drift,
                    })
            } else {
                RouteOutcome::TooFew
            };
            RouteVerdict {
                route,
                baseline: b,
                candidate: c,
                outcome,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.is_slower()
            .cmp(&a.is_slower())
            .then(b.slowdown().total_cmp(&a.slowdown()))
            .then_with(|| a.route.cmp(&b.route))
    });
    Ok(RouteReport {
        rows,
        significance,
        per_route_significance,
        min_requests,
        unreadable,
    })
}

/// An empty sketch with the accuracy of `like`.
fn emptied(like: &DdSketch) -> DdSketch {
    let mut sketch = like.clone();
    sketch.clear();
    sketch
}

/// The human report.
#[must_use]
pub fn render(report: &RouteReport) -> String {
    let mut out = String::new();
    let p = |s: &DdSketch, q: f64| s.quantile(q).map_or_else(|| "-".into(), fmt_ms);
    let width = report
        .rows
        .iter()
        .map(|row| row.route.chars().count())
        .max()
        .unwrap_or(0)
        .max(5);
    let _ = writeln!(out, "\u{1F342} Canary verdict by route");
    let _ = writeln!(
        out,
        "      {:<width$} {:>8} {:>8} {:>17} {:>17} {:>9} {:>9}",
        "route",
        "stable",
        "canary",
        "p50 stable→canary",
        "p99 stable→canary",
        "slowdown",
        "allowed"
    );
    for row in &report.rows {
        let (mark, slowdown, allowed) = match &row.outcome {
            RouteOutcome::Judged {
                drift,
                slower,
                critical,
            } => (
                if *slower { "\u{274C}" } else { "\u{2705}" },
                format!("{:.3}", drift.slowdown()),
                format!("{critical:.3}"),
            ),
            RouteOutcome::TooFew => ("\u{00B7} ", "too few".to_owned(), "-".to_owned()),
        };
        let _ = writeln!(
            out,
            "   {mark} {:<width$} {:>8} {:>8} {:>17} {:>17} {:>9} {:>9}",
            row.route,
            row.baseline.count(),
            row.candidate.count(),
            format!("{}→{}", p(&row.baseline, 0.5), p(&row.candidate, 0.5)),
            format!("{}→{}", p(&row.baseline, 0.99), p(&row.candidate, 0.99)),
            slowdown,
            allowed,
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "   {} key(s) tested at significance {:.2e} each ({} overall, Bonferroni); \
         keys with fewer than {} requests on either side are not tested.",
        report.judged(),
        report.per_route_significance,
        report.significance,
        report.min_requests
    );
    for (name, n) in [
        ("stable", report.unreadable.0),
        ("canary", report.unreadable.1),
    ] {
        if n > 0 {
            let _ = writeln!(
                out,
                "   ({n} line(s) without a latency skipped in the {name} log)"
            );
        }
    }
    let _ = writeln!(out);
    let slower: Vec<&str> = report
        .rows
        .iter()
        .filter(|row| row.is_slower())
        .map(|row| row.route.as_str())
        .collect();
    if slower.is_empty() {
        let _ = writeln!(
            out,
            "   \u{2705} NOT SLOWER: no route's latencies moved further than chance allows."
        );
    } else {
        let _ = writeln!(out, "   \u{274C} SLOWER: {}. Roll back.", slower.join(", "));
    }
    out
}

fn read_file(
    path: &Path,
    which: &'static str,
    accuracy: f64,
    max_routes: usize,
    like: Option<&RouteSamples>,
) -> Result<RouteSamples, VerdictError> {
    let file = std::fs::File::open(path).map_err(|source| VerdictError::Read { which, source })?;
    read_route_samples(std::io::BufReader::new(file), accuracy, max_routes, like)
        .map_err(|source| VerdictError::Read { which, source })
}

/// Reads both logs and reaches a verdict per route. Returns the process exit
/// code: `0`, [`super::EXIT_SLOWER`] or `1`.
#[must_use]
pub fn run(opts: &VerdictOptions<'_>) -> i32 {
    let report = read_file(
        opts.baseline,
        "baseline",
        opts.accuracy,
        opts.max_routes,
        None,
    )
    .and_then(|baseline| {
        let candidate = read_file(
            opts.candidate,
            "candidate",
            opts.accuracy,
            opts.max_routes,
            Some(&baseline),
        )?;
        judge_routes(baseline, candidate, opts.significance, opts.min_requests)
    });
    let report = match report {
        Ok(report) => report,
        Err(e) => {
            eprintln!("\u{274C} {e}");
            return 1;
        }
    };
    eprint!("{}", render(&report));
    if !report.is_slower() {
        return 0;
    }
    if opts.rollback {
        eprintln!();
        let worst = report
            .rows
            .iter()
            .filter(|row| row.is_slower())
            .map(|row| format!("{} slowdown {:.3}", row.route, row.slowdown()))
            .collect::<Vec<_>>()
            .join("; ");
        let reason = format!(
            "autumn canary verdict --by-route: {worst} (significance {} overall)",
            report.significance
        );
        crate::canary::run_rollback(&crate::canary::RollbackOptions {
            reason: Some(&reason),
            requested_by: Some("autumn canary verdict"),
            flag_file: opts.flag_file,
        });
    }
    super::EXIT_SLOWER
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str, max_routes: usize) -> RouteSamples {
        read_route_samples(text.as_bytes(), 0.01, max_routes, None).unwrap()
    }

    fn read_like(text: &str, max_routes: usize, baseline: &RouteSamples) -> RouteSamples {
        read_route_samples(text.as_bytes(), 0.01, max_routes, Some(baseline)).unwrap()
    }

    /// A JSON access-log line, as Autumn writes it.
    fn json(method: &str, route: &str, ms: f64) -> String {
        format!(
            "{{\"level\":\"INFO\",\"fields\":{{\"message\":\"request served\",\"method\":\"{method}\",\
             \"route\":\"{route}\",\"status\":200,\"duration_ms\":{ms}}}}}\n"
        )
    }

    /// 2,000 requests to `/items/{id}` at 1..=20 ms, and `search_n` to
    /// `/search` at `search_ms(i)`.
    fn log(search_n: u32, search_ms: impl Fn(u32) -> f64) -> String {
        let mut out = String::new();
        for i in 0..2_000u32 {
            out.push_str(&json("GET", "/items/{id}", f64::from(i % 20 + 1)));
        }
        for i in 0..search_n {
            out.push_str(&json("GET", "/search", search_ms(i)));
        }
        out
    }

    #[test]
    fn keys_lines_by_method_and_route_in_every_log_format() {
        let text = "\
12.5
{\"method\":\"GET\",\"route\":\"/a\",\"duration_ms\":1}
{\"fields\":{\"method\":\"POST\",\"route\":\"/a\",\"duration_ms\":2}}
{\"fields\":{\"route\":\"/b\",\"duration_ms\":3}}
2026-12-01T00:00:00Z  INFO autumn::access: request served method=GET route=/items/{id} status=200 duration_ms=3.25
  2026-12-01T10:46:24Z  INFO autumn::access: request served, method: GET, route: \"/items/{id}\", status: 200, duration_ms: 12.5
    at src/main.rs:6
\u{1b}[1;32mmethod\u{1b}[0m\u{1b}[32m: GET, \u{1b}[1;32mroute\u{1b}[0m\u{1b}[32m: \"/c\", \u{1b}[1;32mduration_ms\u{1b}[0m\u{1b}[32m: 40
not a latency
";
        let s = read(text, 64);
        let counts: Vec<(&str, u64)> = s
            .routes
            .iter()
            .map(|(k, v)| (k.as_str(), v.count()))
            .collect();
        assert_eq!(
            counts,
            [
                ("(no route)", 1),
                ("/b", 1),
                ("GET /a", 1),
                ("GET /c", 1),
                ("GET /items/{id}", 2),
                ("POST /a", 1),
            ]
        );
        assert_eq!(s.all.count(), 7);
        assert_eq!(s.unreadable, 1);
    }

    #[test]
    fn a_key_inside_another_word_is_not_the_route() {
        assert_eq!(
            route_key("upstream_route=/x route=/y duration_ms=1"),
            Some("/y".to_owned())
        );
        assert_eq!(route_key("route= duration_ms=1"), None);
    }

    #[test]
    fn routes_past_the_cap_share_one_sketch() {
        let mut text = String::new();
        for i in 0..10 {
            text.push_str(&json("GET", &format!("/users/{i}"), 1.0));
        }
        text.push_str(&json("GET", "/users/0", 1.0));
        text.push_str("5\n");
        let s = read(&text, 3);
        assert_eq!(s.routes.len(), 5, "3 named + other + unlabeled");
        assert_eq!(s.routes["GET /users/0"].count(), 2);
        assert_eq!(s.routes[OTHER].count(), 7);
        assert_eq!(s.all.count(), 12);
    }

    #[test]
    fn the_route_cap_maps_both_logs_the_same_way() {
        // Identical traffic, written in a different order: past the cap, the
        // two logs must still put the same routes under `(other routes)`.
        let fast: String = (0..100).map(|_| json("GET", "/fast", 1.0)).collect();
        let slow: String = (0..100).map(|_| json("GET", "/slow", 100.0)).collect();
        let baseline = read(&format!("{slow}{fast}"), 1);
        let candidate = read_like(&format!("{fast}{slow}"), 1, &baseline);
        assert_eq!(candidate.routes["GET /slow"].count(), 100);
        assert_eq!(candidate.routes[OTHER].count(), 100);
        assert!(!candidate.routes.contains_key("GET /fast"));

        let report = judge_routes(baseline, candidate, 0.01, 30).unwrap();
        assert!(!report.is_slower(), "{}", render(&report));
        assert_eq!(report.judged(), 3);
    }

    #[test]
    fn a_new_candidate_route_is_kept_only_while_the_baseline_never_overflowed() {
        let baseline = read(&json("GET", "/a", 1.0), 2);
        let candidate = read_like(&json("GET", "/b", 1.0), 2, &baseline);
        assert!(candidate.routes.contains_key("GET /b"));

        let baseline = read(&(json("GET", "/a", 1.0) + &json("GET", "/b", 1.0)), 1);
        assert!(baseline.routes.contains_key(OTHER));
        let candidate = read_like(&json("GET", "/c", 1.0), 1, &baseline);
        assert_eq!(candidate.routes[OTHER].count(), 1);
        assert!(!candidate.routes.contains_key("GET /c"));
    }

    #[test]
    fn a_slow_route_hidden_in_the_whole_log_is_named() {
        // /search is 2% of the traffic and 10x slower on the canary.
        let stable = log(40, |i| f64::from(i % 20 + 1));
        let canary = log(40, |i| f64::from(i % 20 + 1) * 10.0);

        // The whole-log test does not see it.
        let whole = super::super::judge(
            super::super::read_samples(stable.as_bytes(), 0.01).unwrap(),
            super::super::read_samples(canary.as_bytes(), 0.01).unwrap(),
            0.01,
        )
        .unwrap();
        assert!(!whole.is_slower(), "the whole-log test should miss it");

        let report = judge_routes(read(&stable, 64), read(&canary, 64), 0.01, 30).unwrap();
        assert!(report.is_slower());
        assert_eq!(report.rows[0].route, "GET /search");
        assert!(report.rows[0].is_slower());
        let others: Vec<&str> = report
            .rows
            .iter()
            .filter(|r| r.is_slower())
            .map(|r| r.route.as_str())
            .collect();
        assert_eq!(others, ["GET /search"]);
        assert_eq!(report.judged(), 3, "(all routes), /items/{{id}}, /search");
        assert!((report.per_route_significance - 0.01 / 3.0).abs() < 1e-12);
        let text = render(&report);
        assert!(text.contains("SLOWER: GET /search. Roll back."), "{text}");
    }

    #[test]
    fn the_same_traffic_is_not_slower_on_any_route() {
        let stable = log(500, |i| f64::from(i % 50 + 1));
        let report = judge_routes(read(&stable, 64), read(&stable, 64), 0.01, 30).unwrap();
        assert!(!report.is_slower());
        assert!(render(&report).contains("NOT SLOWER"));
    }

    #[test]
    fn a_faster_route_passes() {
        let stable = log(500, |i| f64::from(i % 50 + 1) * 4.0);
        let canary = log(500, |i| f64::from(i % 50 + 1));
        let report = judge_routes(read(&stable, 64), read(&canary, 64), 0.01, 30).unwrap();
        assert!(!report.is_slower());
    }

    #[test]
    fn a_route_with_too_few_requests_is_reported_but_not_tested() {
        let stable = log(5, |_| 1.0);
        let canary = log(5, |_| 1_000.0);
        let report = judge_routes(read(&stable, 64), read(&canary, 64), 0.01, 30).unwrap();
        assert!(!report.is_slower());
        let search = report
            .rows
            .iter()
            .find(|r| r.route == "GET /search")
            .unwrap();
        assert!(matches!(search.outcome, RouteOutcome::TooFew));
        assert_eq!(report.rows.last().unwrap().route, "GET /search");
        assert!(render(&report).contains("too few"));
    }

    #[test]
    fn a_route_on_one_side_only_is_not_tested() {
        let stable = log(0, |_| 1.0);
        let canary = log(100, |_| 1_000.0);
        let report = judge_routes(read(&stable, 64), read(&canary, 64), 0.01, 30).unwrap();
        let search = report
            .rows
            .iter()
            .find(|r| r.route == "GET /search")
            .unwrap();
        assert_eq!(search.baseline.count(), 0);
        assert!(matches!(search.outcome, RouteOutcome::TooFew));
    }

    #[test]
    fn a_single_key_log_has_no_all_routes_row() {
        let stable = "1\n2\n3\n";
        let report = judge_routes(read(stable, 64), read(stable, 64), 0.01, 1).unwrap();
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].route, UNLABELED);
        assert!((report.per_route_significance - 0.01).abs() < 1e-12);
    }

    #[test]
    fn an_empty_log_has_no_verdict() {
        let err = judge_routes(read("# nothing\n", 64), read("1\n", 64), 0.01, 1).unwrap_err();
        assert!(matches!(err, VerdictError::Empty { which: "baseline" }));
        let err = judge_routes(read("1\n", 64), read("junk\n", 64), 0.01, 1).unwrap_err();
        assert!(matches!(err, VerdictError::Empty { which: "candidate" }));
    }

    #[test]
    fn run_exits_two_and_names_the_route_in_the_rollback_flag() {
        let tmp = tempfile::TempDir::new().unwrap();
        let stable = tmp.path().join("stable.log");
        let canary = tmp.path().join("canary.log");
        let flag = tmp.path().join("rollback.json");
        std::fs::write(&stable, log(40, |i| f64::from(i % 20 + 1))).unwrap();
        std::fs::write(&canary, log(40, |i| f64::from(i % 20 + 1) * 10.0)).unwrap();
        let opts = VerdictOptions {
            baseline: &stable,
            candidate: &canary,
            significance: 0.01,
            accuracy: 0.01,
            rollback: true,
            flag_file: Some(&flag),
            by_route: true,
            min_requests: 30,
            max_routes: 64,
            errors: false,
        };
        assert_eq!(super::super::run(&opts), super::super::EXIT_SLOWER);
        let signal = autumn_web::canary::CanaryState::load_rollback_flag(&flag)
            .unwrap()
            .unwrap();
        let reason = signal.reason.unwrap();
        assert!(
            reason.starts_with("autumn canary verdict --by-route: GET /search"),
            "{reason}"
        );

        std::fs::remove_file(&flag).unwrap();
        let opts = VerdictOptions {
            baseline: &canary,
            candidate: &stable,
            ..opts
        };
        assert_eq!(super::super::run(&opts), 0);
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
            by_route: true,
            min_requests: 30,
            max_routes: 64,
            errors: false,
        };
        assert_eq!(run(&opts), 1);
    }
}
