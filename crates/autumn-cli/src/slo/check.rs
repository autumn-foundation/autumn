//! `autumn slo check`: grade the `[[slo]]` tables of `autumn.toml` against a
//! request log, before any Prometheus exists.
//!
//! The command reads Autumn's access log (the `request served` events, in
//! JSON or text form) and counts, for each SLO, the good and all events the
//! generated Prometheus rules would count:
//!
//! - **availability, all routes**: every response; bad when it is 5xx.
//! - **availability, one route**: the responses of that route; bad when 5xx.
//! - **latency**: the non-5xx requests of the route (or of every matched
//!   route, `_unmatched` left out); good when they finished in
//!   `threshold_ms` or less.
//!
//! Each SLO gets its good ratio, the share of its error budget the log
//! spent, and a verdict. A latency SLO also gets the tightest histogram bound
//! it would have met, so a threshold can be tuned from real traffic. The
//! counts are exact and the log is streamed, so memory does not grow with the
//! log.
//!
//! Exit codes: `0` every SLO with traffic met its objective, `2` at least one
//! missed it, `1` the configuration or the log could not be read.

use std::fmt::{self, Write as _};
use std::io::BufRead;
use std::path::Path;

use autumn_web::slo::{LATENCY_BUCKETS_MS, PPM, Sli, Slo, format_decimal};

use crate::canary_verdict::{is_pretty_continuation, latency_ms, routes::text_field, strip_ansi};

/// The exit code for a log on which at least one SLO missed its objective.
pub const EXIT_MISSED: i32 = 2;

/// The route label of a request that matched no route.
const UNMATCHED: &str = "_unmatched";

/// One request read from the log.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub route: String,
    pub status: u16,
    pub ms: f64,
}

/// The events one SLO counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tally {
    /// Every event in the SLO's scope.
    pub total: u64,
    /// The bad events among them.
    pub bad: u64,
    /// Latency SLOs only: for each bound of [`LATENCY_BUCKETS_MS`], the
    /// events that finished at or under it.
    pub within: Vec<u64>,
}

/// One SLO and what the log says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grade {
    pub slo: Slo,
    pub tally: Tally,
}

/// The verdict on one SLO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// No event in the log fell in the SLO's scope.
    NoData,
    /// The good ratio is at or above the objective.
    Met,
    /// The good ratio is below the objective.
    Missed,
}

impl Grade {
    /// The verdict, from exact integer math.
    #[must_use]
    pub fn outcome(&self) -> Outcome {
        if self.tally.total == 0 {
            Outcome::NoData
        } else if meets(self.slo.budget_ppm(), self.tally.total, self.tally.bad) {
            Outcome::Met
        } else {
            Outcome::Missed
        }
    }

    /// The share of the error budget the log spent: `1.0` is all of it.
    /// This is also the burn rate over the log's time span.
    #[must_use]
    pub fn budget_spent(&self) -> f64 {
        if self.tally.total == 0 {
            return 0.0;
        }
        #[allow(clippy::cast_precision_loss, reason = "a display ratio")]
        let error_ratio = self.tally.bad as f64 / self.tally.total as f64;
        error_ratio * f64::from(PPM) / f64::from(self.slo.budget_ppm())
    }

    /// Latency SLOs only: the smallest bound of [`LATENCY_BUCKETS_MS`] at
    /// which the log meets the objective, if any does.
    #[must_use]
    pub fn tightest_threshold_ms(&self) -> Option<u64> {
        if self.tally.total == 0 {
            return None;
        }
        LATENCY_BUCKETS_MS
            .iter()
            .zip(&self.tally.within)
            .find(|&(_, &within)| {
                meets(
                    self.slo.budget_ppm(),
                    self.tally.total,
                    self.tally.total - within,
                )
            })
            .map(|(&bound, _)| bound)
    }
}

/// `bad / total <= budget_ppm / PPM`, exactly.
fn meets(budget_ppm: u32, total: u64, bad: u64) -> bool {
    u128::from(bad) * u128::from(PPM) <= u128::from(budget_ppm) * u128::from(total)
}

/// Every SLO graded against one log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub grades: Vec<Grade>,
    /// Request lines read.
    pub requests: u64,
    /// Lines that were not a request with a latency, a route and a status
    /// (not counting blank lines, `#` comments and the pretty format's
    /// `at …` / `in …` lines).
    pub skipped: u64,
}

impl Report {
    /// Whether any SLO missed its objective.
    #[must_use]
    pub fn missed(&self) -> bool {
        self.grades.iter().any(|g| g.outcome() == Outcome::Missed)
    }
}

/// Grades `slos` against every request in `reader`.
///
/// # Errors
///
/// The reader's I/O error.
pub fn grade(slos: &[Slo], reader: impl BufRead) -> std::io::Result<Report> {
    let mut grades: Vec<Grade> = slos
        .iter()
        .map(|slo| Grade {
            slo: slo.clone(),
            tally: Tally {
                total: 0,
                bad: 0,
                within: match slo.sli {
                    Sli::Latency { .. } => vec![0; LATENCY_BUCKETS_MS.len()],
                    Sli::Availability { .. } => Vec::new(),
                },
            },
        })
        .collect();
    let mut requests = 0u64;
    let mut skipped = 0u64;
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || is_pretty_continuation(trimmed) {
            continue;
        }
        let Some(request) = parse_request(trimmed) else {
            skipped = skipped.saturating_add(1);
            continue;
        };
        requests = requests.saturating_add(1);
        for grade in &mut grades {
            count(grade, &request);
        }
    }
    Ok(Report {
        grades,
        requests,
        skipped,
    })
}

/// Adds one request to one SLO, with the scope of the Prometheus rules.
fn count(grade: &mut Grade, request: &Request) {
    let Some(bad) = classify(&grade.slo, request) else {
        return;
    };
    let tally = &mut grade.tally;
    tally.total += 1;
    tally.bad += u64::from(bad);
    if let Sli::Latency { .. } = grade.slo.sli {
        for (within, &bound) in tally.within.iter_mut().zip(&LATENCY_BUCKETS_MS) {
            *within += u64::from(!over(request, bound));
        }
    }
}

/// Whether `request` is a bad event of `slo`, or `None` when it is out of
/// the SLO's scope. The scope is the one the generated Prometheus rules use.
#[must_use]
pub fn classify(slo: &Slo, request: &Request) -> Option<bool> {
    let server_error = request.status >= 500;
    match &slo.sli {
        Sli::Availability { route } => {
            if route.as_deref().is_some_and(|r| r != request.route) {
                return None;
            }
            Some(server_error)
        }
        Sli::Latency {
            route,
            threshold_ms,
        } => {
            let in_scope = route
                .as_deref()
                .map_or(request.route != UNMATCHED, |r| r == request.route);
            if !in_scope || server_error {
                return None;
            }
            Some(over(request, *threshold_ms))
        }
    }
}

/// Whether `request` took longer than `bound` milliseconds.
fn over(request: &Request, bound: u64) -> bool {
    #[allow(clippy::cast_precision_loss, reason = "bounds are at most 10 000")]
    let bound = bound as f64;
    request.ms > bound
}

/// The route, status and latency of one access-log line.
#[must_use]
pub fn parse_request(line: &str) -> Option<Request> {
    let ms = latency_ms(line).filter(|ms| ms.is_finite() && *ms >= 0.0)?;
    let (route, status) = if line.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        let field = |name: &str| value.get(name).or_else(|| value.get("fields")?.get(name));
        let status = field("status")?;
        let status = status.as_u64().or_else(|| status.as_str()?.parse().ok())?;
        (field("route")?.as_str()?.to_owned(), status)
    } else {
        let plain = if line.contains('\u{1b}') {
            std::borrow::Cow::Owned(strip_ansi(line))
        } else {
            std::borrow::Cow::Borrowed(line)
        };
        (
            text_field(&plain, "route")?.to_owned(),
            text_field(&plain, "status")?.parse().ok()?,
        )
    };
    Some(Request {
        route,
        status: u16::try_from(status)
            .ok()
            .filter(|s| (100..600).contains(s))?,
        ms,
    })
}

/// The human report.
#[must_use]
pub fn render(report: &Report, source: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "\u{1F342} SLO check: {source} ({} request(s))",
        report.requests
    );
    if report.skipped > 0 {
        let _ = writeln!(
            out,
            "   ({} line(s) without a route, a status and a latency skipped)",
            report.skipped
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "   {:<20} {:<34} {:>9} {:>9} {:>9} {:>8}  verdict",
        "SLO", "SLI", "events", "good", "objective", "budget"
    );
    for grade in &report.grades {
        let tally = &grade.tally;
        let good = if tally.total == 0 {
            "-".to_owned()
        } else {
            percent(tally.total - tally.bad, tally.total)
        };
        let budget = if tally.total == 0 {
            "-".to_owned()
        } else {
            format!("{:.0}%", grade.budget_spent() * 100.0)
        };
        let verdict = match grade.outcome() {
            Outcome::NoData => "no data".to_owned(),
            Outcome::Met => "\u{2705} met".to_owned(),
            Outcome::Missed => "\u{274C} missed".to_owned(),
        };
        let _ = writeln!(
            out,
            "   {:<20} {:<34} {:>9} {:>9} {:>9} {:>8}  {verdict}",
            grade.slo.name,
            Scope(&grade.slo),
            tally.total,
            good,
            format!("{}%", format_decimal(u64::from(grade.slo.objective_ppm), 4)),
            budget,
        );
    }
    let hints: Vec<String> = report
        .grades
        .iter()
        .filter_map(|grade| {
            let Sli::Latency { threshold_ms, .. } = grade.slo.sli else {
                return None;
            };
            if grade.tally.total == 0 {
                return None;
            }
            Some(match grade.tightest_threshold_ms() {
                Some(tightest) if tightest == threshold_ms => format!(
                    "{}: {threshold_ms} ms is already the tightest bound this traffic meets.",
                    grade.slo.name
                ),
                Some(tightest) if tightest < threshold_ms => format!(
                    "{}: this traffic also meets the tighter threshold_ms = {tightest}.",
                    grade.slo.name
                ),
                Some(tightest) => format!(
                    "{}: this traffic would meet threshold_ms = {tightest}.",
                    grade.slo.name
                ),
                None => format!(
                    "{}: this traffic meets no bound up to {} ms.",
                    grade.slo.name,
                    LATENCY_BUCKETS_MS[LATENCY_BUCKETS_MS.len() - 1]
                ),
            })
        })
        .collect();
    if !hints.is_empty() {
        let _ = writeln!(out);
        for hint in hints {
            let _ = writeln!(out, "   {hint}");
        }
    }
    out
}

/// `part / whole` as a percentage with two decimals, rounded down so that a
/// ratio just under an objective never prints as equal to it.
fn percent(part: u64, whole: u64) -> String {
    let basis_points = u128::from(part) * 10_000 / u128::from(whole);
    let basis_points = u64::try_from(basis_points).unwrap_or(u64::MAX);
    format!("{}%", format_decimal(basis_points, 2))
}

/// The SLI and its route, for the report.
pub struct Scope<'a>(pub &'a Slo);

impl fmt::Display for Scope<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match &self.0.sli {
            Sli::Availability { route } => format!(
                "availability {}",
                route.as_deref().unwrap_or("(all routes)")
            ),
            Sli::Latency {
                route,
                threshold_ms,
            } => format!(
                "latency <= {threshold_ms}ms {}",
                route.as_deref().unwrap_or("(all routes)")
            ),
        };
        f.pad(&text)
    }
}

/// Grades the SLOs of `autumn.toml` against the log at `log` (`-` reads
/// standard input). Returns the process exit code.
#[must_use]
pub fn run(log: &Path) -> i32 {
    load_slos().map_or(1, |slos| run_with(&slos, log))
}

/// The validated `[[slo]]` tables of `autumn.toml`, or `None` after the
/// error is printed.
#[must_use]
pub fn load_slos() -> Option<Vec<Slo>> {
    let config = match autumn_web::config::AutumnConfig::load_lenient_unknown_roots() {
        Ok(config) => config,
        Err(e) => {
            eprintln!("Error: failed to load configuration: {e}");
            return None;
        }
    };
    match autumn_web::slo::validate(&config.slo) {
        Ok(slos) => Some(slos),
        Err(e) => {
            eprintln!("Error: {e}");
            None
        }
    }
}

/// Reads the log at `log` (`-` is standard input) with `read`. Returns the
/// name of the source for the report and what `read` returned.
pub fn read_log<T, E: From<std::io::Error>>(
    log: &Path,
    read: impl FnOnce(&mut dyn BufRead) -> Result<T, E>,
) -> (String, Result<T, E>) {
    if log == Path::new("-") {
        (
            "standard input".to_owned(),
            read(&mut std::io::stdin().lock()),
        )
    } else {
        let result = std::fs::File::open(log)
            .map_err(E::from)
            .and_then(|file| read(&mut std::io::BufReader::new(file)));
        (log.display().to_string(), result)
    }
}

/// [`run`] with the SLOs already read.
#[must_use]
pub fn run_with(slos: &[Slo], log: &Path) -> i32 {
    if slos.is_empty() {
        eprintln!("Error: autumn.toml declares no [[slo]] table; see docs/guide/slo.md");
        return 1;
    }
    let (source, report) = read_log(log, |reader| grade(slos, reader));
    let report = match report {
        Ok(report) => report,
        Err(e) => {
            eprintln!("Error: cannot read the log {source}: {e}");
            return 1;
        }
    };
    if report.requests == 0 {
        eprintln!(
            "Error: the log {source} holds no request (expected Autumn access-log lines with \
             `route`, `status` and `duration_ms`)"
        );
        return 1;
    }
    print!("{}", render(&report, &source));
    if report.missed() { EXIT_MISSED } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use autumn_web::slo::{SliKind, SloConfig, validate};

    /// `(name, objective, sli, route, threshold_ms)` for one `[[slo]]` table.
    type Table<'a> = (&'a str, f64, SliKind, Option<&'a str>, Option<u64>);

    fn slos(configs: &[Table<'_>]) -> Vec<Slo> {
        let configs: Vec<SloConfig> = configs
            .iter()
            .map(|&(name, objective, sli, route, threshold_ms)| SloConfig {
                name: name.to_owned(),
                objective,
                sli,
                route: route.map(str::to_owned),
                threshold_ms,
                description: None,
            })
            .collect();
        validate(&configs).expect("valid SLOs")
    }

    fn json(route: &str, status: u16, ms: f64) -> String {
        format!(
            r#"{{"level":"INFO","fields":{{"message":"request served","method":"GET","route":"{route}","status":{status},"duration_ms":{ms},"request_id":"r"}}}}"#
        )
    }

    fn report(slos: &[Slo], lines: &[String]) -> Report {
        grade(slos, lines.join("\n").as_bytes()).expect("in-memory read")
    }

    #[test]
    fn reads_route_status_and_latency_in_every_log_format() {
        let pretty = "  INFO autumn_web::access: request served, method: GET, route: /a, \
                      status: 503, duration_ms: 12.5, request_id: \"r\"";
        let compact = "INFO request served method=GET route=/a status=200 duration_ms=3";
        let ansi = "\u{1b}[2mroute\u{1b}[0m=/a \u{1b}[2mstatus\u{1b}[0m=200 \
                    \u{1b}[2mduration_ms\u{1b}[0m=7";
        let top_level = r#"{"route":"/a","status":"404","duration_ms":1}"#;
        for (line, status, ms) in [
            (json("/a", 200, 4.0).as_str(), 200, 4.0),
            (pretty, 503, 12.5),
            (compact, 200, 3.0),
            (ansi, 200, 7.0),
            (top_level, 404, 1.0),
        ] {
            assert_eq!(
                parse_request(line),
                Some(Request {
                    route: "/a".to_owned(),
                    status,
                    ms
                }),
                "{line}"
            );
        }
    }

    #[test]
    fn a_line_without_route_status_or_latency_is_skipped() {
        let slos = slos(&[("avail", 99.0, SliKind::Availability, None, None)]);
        let lines = vec![
            "12.5".to_owned(),
            r#"{"route":"/a","duration_ms":1}"#.to_owned(),
            r#"{"route":"/a","status":200}"#.to_owned(),
            r#"{"route":"/a","status":999,"duration_ms":1}"#.to_owned(),
            "# comment".to_owned(),
            String::new(),
            "    at src/main.rs:12".to_owned(),
            json("/a", 200, 1.0),
        ];
        let report = report(&slos, &lines);
        assert_eq!((report.requests, report.skipped), (1, 4));
    }

    #[test]
    fn availability_counts_5xx_as_bad_on_its_scope() {
        let slos = slos(&[
            ("all", 99.0, SliKind::Availability, None, None),
            ("orders", 99.0, SliKind::Availability, Some("/orders"), None),
        ]);
        let mut lines = vec![json("/orders", 500, 1.0), json(UNMATCHED, 404, 1.0)];
        lines.extend((0..98).map(|_| json("/home", 200, 1.0)));
        let report = report(&slos, &lines);
        let all = &report.grades[0];
        assert_eq!((all.tally.total, all.tally.bad), (100, 1));
        assert_eq!(all.outcome(), Outcome::Met);
        assert!((all.budget_spent() - 1.0).abs() < 1e-9);
        let orders = &report.grades[1];
        assert_eq!((orders.tally.total, orders.tally.bad), (1, 1));
        assert_eq!(orders.outcome(), Outcome::Missed);
        assert!(report.missed());
    }

    #[test]
    fn latency_leaves_out_5xx_and_unmatched_and_counts_the_bound_inclusive() {
        let slos = slos(&[
            ("fast", 50.0, SliKind::Latency, None, Some(100)),
            ("orders", 50.0, SliKind::Latency, Some("/orders"), Some(100)),
        ]);
        let lines = vec![
            json("/orders", 200, 100.0),
            json("/orders", 200, 100.5),
            json("/orders", 503, 5_000.0),
            json(UNMATCHED, 404, 9_000.0),
            json("/home", 200, 1.0),
        ];
        let report = report(&slos, &lines);
        let fast = &report.grades[0];
        assert_eq!((fast.tally.total, fast.tally.bad), (3, 1));
        assert_eq!(fast.outcome(), Outcome::Met);
        let orders = &report.grades[1];
        assert_eq!((orders.tally.total, orders.tally.bad), (2, 1));
        assert_eq!(orders.outcome(), Outcome::Met, "1/2 bad is exactly 50 %");
    }

    #[test]
    fn the_verdict_is_exact_at_the_objective() {
        let slos = slos(&[("avail", 99.9, SliKind::Availability, None, None)]);
        let mut lines = vec![json("/a", 500, 1.0)];
        lines.extend((0..999).map(|_| json("/a", 200, 1.0)));
        assert_eq!(report(&slos, &lines).grades[0].outcome(), Outcome::Met);
        lines.pop();
        assert_eq!(report(&slos, &lines).grades[0].outcome(), Outcome::Missed);
    }

    #[test]
    fn the_tightest_bound_is_the_smallest_the_traffic_meets() {
        let slos = slos(&[("p90", 90.0, SliKind::Latency, None, Some(25))]);
        // 90 requests at 30 ms, 10 at 300 ms: 90 % finish by 50 ms, 100 % by 500 ms.
        let mut lines: Vec<String> = (0..90).map(|_| json("/a", 200, 30.0)).collect();
        lines.extend((0..10).map(|_| json("/a", 200, 300.0)));
        let report = report(&slos, &lines);
        let grade = &report.grades[0];
        assert_eq!(grade.outcome(), Outcome::Missed);
        assert_eq!(grade.tightest_threshold_ms(), Some(50));
        let text = render(&report, "access.log");
        assert!(text.contains("would meet threshold_ms = 50"), "{text}");
        assert!(
            (grade.budget_spent() - 10.0).abs() < 1e-9,
            "every request over 25 ms: 10x a 10 % budget"
        );

        let at_fifty = super::tests::slos(&[("p90", 90.0, SliKind::Latency, None, Some(50))]);
        let text = render(
            &super::grade(&at_fifty, lines.join("\n").as_bytes()).unwrap(),
            "x",
        );
        assert!(
            text.contains("50 ms is already the tightest bound"),
            "{text}"
        );
    }

    #[test]
    fn no_bound_is_named_when_the_traffic_meets_none() {
        let slos = slos(&[("p99", 99.0, SliKind::Latency, None, Some(10_000))]);
        let lines: Vec<String> = (0..10).map(|_| json("/a", 200, 20_000.0)).collect();
        let report = report(&slos, &lines);
        assert_eq!(report.grades[0].tightest_threshold_ms(), None);
        assert!(render(&report, "x").contains("meets no bound up to 10000 ms"));
    }

    #[test]
    fn an_slo_with_no_traffic_has_no_verdict() {
        let slos = slos(&[("orders", 99.0, SliKind::Availability, Some("/orders"), None)]);
        let report = report(&slos, &[json("/home", 500, 1.0)]);
        assert_eq!(report.grades[0].outcome(), Outcome::NoData);
        assert!(!report.missed());
        assert!(render(&report, "x").contains("no data"));
    }

    #[test]
    fn the_report_names_each_slo_and_its_verdict() {
        let slos = slos(&[
            ("availability", 99.0, SliKind::Availability, None, None),
            (
                "orders-latency",
                99.0,
                SliKind::Latency,
                Some("/orders"),
                Some(250),
            ),
        ]);
        let mut lines: Vec<String> = (0..99).map(|_| json("/orders", 200, 10.0)).collect();
        lines.push(json("/orders", 200, 400.0));
        let text = render(&report(&slos, &lines), "access.log");
        assert!(
            text.contains("SLO check: access.log (100 request(s))"),
            "{text}"
        );
        assert!(text.contains("availability (all routes)"), "{text}");
        assert!(text.contains("latency <= 250ms /orders"), "{text}");
        let row = |name: &str| {
            text.lines()
                .find(|line| line.trim_start().starts_with(name))
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
        };
        // name, SLI words, events, good, objective, budget, verdict
        assert_eq!(
            row("availability"),
            [
                "availability",
                "availability",
                "(all",
                "routes)",
                "100",
                "100%",
                "99%",
                "0%",
                "\u{2705}",
                "met"
            ]
        );
        assert_eq!(
            row("orders-latency"),
            [
                "orders-latency",
                "latency",
                "<=",
                "250ms",
                "/orders",
                "100",
                "99%",
                "99%",
                "100%",
                "\u{2705}",
                "met"
            ]
        );
        assert!(
            text.contains("also meets the tighter threshold_ms = 10."),
            "{text}"
        );
    }

    #[test]
    fn a_percentage_just_under_the_objective_does_not_round_up() {
        assert_eq!(percent(9_989, 10_000), "99.89%");
        assert_eq!(percent(99_899, 100_000), "99.89%");
        assert_eq!(percent(1, 3), "33.33%");
    }

    #[test]
    fn run_exits_two_on_a_missed_slo_zero_on_a_met_one_and_one_on_bad_input() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("access.log");
        let mut lines = vec![json("/a", 500, 1.0)];
        lines.extend((0..9).map(|_| json("/a", 200, 1.0)));
        std::fs::write(&log, lines.join("\n")).expect("write log");
        let strict = slos(&[("avail", 99.0, SliKind::Availability, None, None)]);
        let loose = slos(&[("avail", 90.0, SliKind::Availability, None, None)]);
        assert_eq!(run_with(&strict, &log), EXIT_MISSED);
        assert_eq!(run_with(&loose, &log), 0);
        assert_eq!(run_with(&loose, &dir.path().join("missing.log")), 1);
        assert_eq!(run_with(&[], &log), 1);
        let empty = dir.path().join("empty.log");
        std::fs::write(&empty, "12.5\n").expect("write log");
        assert_eq!(run_with(&loose, &empty), 1);
    }
}
