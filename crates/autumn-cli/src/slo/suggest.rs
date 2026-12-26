//! `autumn slo suggest`: a first set of `[[slo]]` tables from a request log.
//!
//! `autumn slo check` grades objectives that `autumn.toml` already declares.
//! This command picks them. It reads the same access log, with the same scope
//! as the generated Prometheus rules, and suggests:
//!
//! - an availability SLO and a latency SLO over all routes;
//! - a latency SLO for each of the busiest routes.
//!
//! Each suggestion is the tightest that passes two rules, both in exact
//! integer math:
//!
//! - **Headroom.** The log spends at most half of the error budget, so
//!   ordinary traffic does not miss the objective.
//! - **Evidence.** The error budget over the log is at least
//!   [`MIN_BUDGET_EVENTS`] requests. A log of 500 requests with no failure
//!   does not show that an app holds 99.99 %.
//!
//! A latency bound is never under [`MIN_THRESHOLD_MS`].
//!
//! The report is TOML, with every remark in a comment, so its output can be
//! appended to `autumn.toml`. An SLI and route that `autumn.toml` already
//! covers is left out.
//!
//! Exit codes: `0` the report was written, `1` the configuration or the log
//! could not be read, or the log holds no request.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::io::{BufRead, Write as _};
use std::path::Path;

use autumn_web::slo::{
    LATENCY_BUCKETS_MS, MAX_NAME_LEN, PPM, Sli, SliKind, Slo, SloConfig, format_decimal, validate,
};

use super::check::{self, Grade, Request, Tally, UNMATCHED};
use crate::log_line::LogLine;

/// The availability objectives to try, in parts per million, tightest first.
///
/// The last one is 95 %: below about 93 % the 14.4x page can never fire.
const AVAILABILITY_LADDER: [u32; 7] = [
    999_900, 999_500, 999_000, 995_000, 990_000, 980_000, 950_000,
];

/// The latency objectives to try, in parts per million, tightest first.
const LATENCY_LADDER: [u32; 2] = [990_000, 950_000];

/// The tightest latency bound to suggest. People do not notice a wait under
/// about 100 ms, so an alert on a tighter bound pages for nothing they see.
const MIN_THRESHOLD_MS: u64 = 100;

/// The fewest requests the error budget must hold over the log.
pub const MIN_BUDGET_EVENTS: u64 = 10;

/// How many of the busiest routes get a latency SLO by default.
pub const DEFAULT_ROUTES: usize = 3;

/// What the log says about one route, or about all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Traffic {
    /// Responses that are not 5xx.
    answered: u64,
    /// 5xx responses.
    failed: u64,
    /// Answered requests at or under each bound of [`LATENCY_BUCKETS_MS`].
    within: [u64; LATENCY_BUCKETS_MS.len()],
}

/// The suggestions for one log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestions {
    /// The suggested SLOs, each with the events it counted.
    pub grades: Vec<Grade>,
    /// Why an SLO was left out. One line each.
    pub notes: Vec<String>,
    /// Request lines read.
    pub requests: u64,
    /// Lines that were not a request with a latency, a route and a status.
    pub skipped: u64,
}

impl Traffic {
    fn add(&mut self, request: &Request) {
        if request.status >= 500 {
            self.failed += 1;
            return;
        }
        self.answered += 1;
        for (within, &bound) in self.within.iter_mut().zip(&LATENCY_BUCKETS_MS) {
            *within += u64::from(!check::over(request, bound));
        }
    }

    /// The tightest availability objective this traffic supports.
    fn availability(&self) -> Result<(u32, Tally), Unsupported> {
        let tally = Tally {
            total: self.answered + self.failed,
            bad: self.failed,
            within: Vec::new(),
        };
        if !shows(loosest(&AVAILABILITY_LADDER), tally.total) {
            return Err(Unsupported::FewRequests(tally.total));
        }
        AVAILABILITY_LADDER
            .into_iter()
            .find(|&ppm| shows(ppm, tally.total) && has_headroom(ppm, &tally))
            .ok_or(Unsupported::Failures {
                failed: self.failed,
                total: tally.total,
            })
            .map(|ppm| (ppm, tally))
    }

    /// The tightest latency objective this traffic supports, and its bound.
    fn latency(&self) -> Result<(u32, u64, Tally), Unsupported> {
        if !shows(loosest(&LATENCY_LADDER), self.answered) {
            return Err(Unsupported::FewRequests(self.answered));
        }
        for ppm in LATENCY_LADDER {
            if !shows(ppm, self.answered) {
                continue;
            }
            let bounds = LATENCY_BUCKETS_MS.iter().zip(&self.within);
            for (&bound, &within) in bounds.filter(|(bound, _)| **bound >= MIN_THRESHOLD_MS) {
                let tally = Tally {
                    total: self.answered,
                    bad: self.answered - within,
                    within: self.within.to_vec(),
                };
                if has_headroom(ppm, &tally) {
                    return Ok((ppm, bound, tally));
                }
            }
        }
        Err(Unsupported::SlowRequests(self.answered))
    }
}

/// Why the log supports no objective of an SLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unsupported {
    /// This many requests are too few for the loosest objective.
    FewRequests(u64),
    /// The failures spend over half the budget of the loosest objective.
    Failures { failed: u64, total: u64 },
    /// No latency bound holds the loosest objective over this many requests.
    SlowRequests(u64),
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Both ladders end at the same objective.
        let objective = loosest(&AVAILABILITY_LADDER);
        let percent = percent(objective);
        match self {
            Self::FewRequests(total) => write!(
                f,
                "{total} request(s) are too few; the loosest objective, {percent}%, needs {}",
                (MIN_BUDGET_EVENTS * u64::from(PPM)).div_ceil(u64::from(PPM - objective))
            ),
            Self::Failures { failed, total } => write!(
                f,
                "{failed} of {total} request(s) failed (5xx), more than half the error budget \
                 of {percent}%"
            ),
            Self::SlowRequests(total) => write!(
                f,
                "too many of {total} request(s) took over {} ms for a {percent}% objective",
                LATENCY_BUCKETS_MS[LATENCY_BUCKETS_MS.len() - 1]
            ),
        }
    }
}

const _: () = assert!(loosest(&AVAILABILITY_LADDER) == loosest(&LATENCY_LADDER));

/// Whether `total` requests are enough to show the objective: its error
/// budget over them is at least [`MIN_BUDGET_EVENTS`] requests.
fn shows(objective_ppm: u32, total: u64) -> bool {
    u128::from(PPM - objective_ppm) * u128::from(total)
        >= u128::from(MIN_BUDGET_EVENTS) * u128::from(PPM)
}

/// Whether the bad events spend at most half of the objective's error budget.
fn has_headroom(objective_ppm: u32, tally: &Tally) -> bool {
    2 * u128::from(tally.bad) * u128::from(PPM)
        <= u128::from(PPM - objective_ppm) * u128::from(tally.total)
}

/// The last objective of a ladder.
const fn loosest(ladder: &[u32]) -> u32 {
    ladder[ladder.len() - 1]
}

fn percent(ppm: u32) -> String {
    format_decimal(u64::from(ppm), 4)
}

/// Suggests SLOs for the traffic in `reader`, next to the `declared` ones.
/// `routes` is how many of the busiest routes get a latency SLO.
///
/// # Errors
///
/// The reader's I/O error.
pub fn suggest(
    declared: &[Slo],
    routes: usize,
    reader: impl BufRead,
) -> std::io::Result<Suggestions> {
    let mut by_route: BTreeMap<String, Traffic> = BTreeMap::new();
    // The two all-routes SLIs differ in scope: only availability counts the
    // requests that matched no route.
    let mut all = Traffic::default();
    let mut matched = Traffic::default();
    let mut requests = 0u64;
    let mut skipped = 0u64;
    for line in reader.lines() {
        let line = line?;
        let Some(line) = LogLine::parse(&line).filter(|line| !line.is_comment()) else {
            continue;
        };
        let Some(request) = check::request(&line) else {
            skipped += 1;
            continue;
        };
        requests += 1;
        all.add(&request);
        if request.route == UNMATCHED {
            continue;
        }
        matched.add(&request);
        if let Some(traffic) = by_route.get_mut(&request.route) {
            traffic.add(&request);
        } else {
            by_route
                .entry(request.route.clone())
                .or_default()
                .add(&request);
        }
    }

    let mut picker = Picker {
        declared,
        names: declared.iter().map(|slo| slo.name.clone()).collect(),
        grades: Vec::new(),
        notes: Vec::new(),
    };
    picker.availability(&all);
    picker.latency(None, &matched);
    let mut busiest: Vec<_> = by_route.iter().collect();
    // The sort is stable, so routes with equal traffic stay in name order.
    busiest.sort_by_key(|(_, traffic)| std::cmp::Reverse(traffic.answered));
    for (route, traffic) in busiest.into_iter().take(routes) {
        picker.latency(Some(route), traffic);
    }
    Ok(Suggestions {
        grades: picker.grades,
        notes: picker.notes,
        requests,
        skipped,
    })
}

/// Collects the suggestions, with names no other SLO has.
struct Picker<'a> {
    declared: &'a [Slo],
    names: BTreeSet<String>,
    grades: Vec<Grade>,
    notes: Vec<String>,
}

impl Picker<'_> {
    fn availability(&mut self, traffic: &Traffic) {
        let covers = |sli: &Sli| matches!(sli, Sli::Availability { route: None });
        if self.is_declared("availability (all routes)", covers) {
            return;
        }
        match traffic.availability() {
            Ok((ppm, tally)) => self.push(
                "availability",
                SliKind::Availability,
                None,
                ppm,
                None,
                tally,
            ),
            Err(why) => self.note("availability (all routes)", &why.to_string()),
        }
    }

    fn latency(&mut self, route: Option<&str>, traffic: &Traffic) {
        // `{:?}` keeps a line break in a route inside its comment.
        let subject = route.map_or_else(
            || "latency (all routes)".to_owned(),
            |route| format!("latency {route:?}"),
        );
        let covers =
            |sli: &Sli| matches!(sli, Sli::Latency { route: own, .. } if own.as_deref() == route);
        if self.is_declared(&subject, covers) {
            return;
        }
        match traffic.latency() {
            Ok((ppm, bound, tally)) => {
                let name = route.map_or_else(|| "latency".to_owned(), latency_name);
                self.push(&name, SliKind::Latency, route, ppm, Some(bound), tally);
            }
            Err(why) => self.note(&subject, &why.to_string()),
        }
    }

    /// Whether a declared SLO `covers` this subject. Notes its name if so.
    fn is_declared(&mut self, subject: &str, covers: impl Fn(&Sli) -> bool) -> bool {
        let Some(slo) = self.declared.iter().find(|slo| covers(&slo.sli)) else {
            return false;
        };
        self.note(subject, &format!("already declared as {}", slo.name));
        true
    }

    fn note(&mut self, subject: &str, why: &str) {
        self.notes.push(format!("{subject}: {why}."));
    }

    fn push(
        &mut self,
        base: &str,
        sli: SliKind,
        route: Option<&str>,
        objective_ppm: u32,
        threshold_ms: Option<u64>,
        tally: Tally,
    ) {
        let mut name = base.to_owned();
        let mut suffix = 2;
        while self.names.contains(&name) {
            name = format!("{base}-{suffix}");
            suffix += 1;
        }
        let config = SloConfig {
            name,
            objective: f64::from(objective_ppm) / 10_000.0,
            sli,
            route: route.map(str::to_owned),
            threshold_ms,
            description: None,
        };
        // The app's own rules decide what fits in `autumn.toml`.
        match validate(std::slice::from_ref(&config)) {
            Ok(slos) => {
                self.names.insert(config.name);
                self.grades
                    .extend(slos.into_iter().next().map(|slo| Grade { slo, tally }));
            }
            Err(e) => self.notes.push(format!("{e}.")),
        }
    }
}

/// The SLO name for the latency of `route`: `/api/orders/{id}` gives
/// `api-orders-id-latency`.
fn latency_name(route: &str) -> String {
    const SUFFIX: &str = "-latency";
    // Room for a `-999` that sets two equal names apart.
    const ROOM: usize = MAX_NAME_LEN - SUFFIX.len() - 4;
    let words: Vec<String> = route
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut stem = words.join("-");
    if stem.is_empty() {
        stem.push_str("root");
    } else if !stem.starts_with(|c: char| c.is_ascii_lowercase()) {
        stem.insert_str(0, "route-");
    }
    stem.truncate(ROOM);
    format!("{}{SUFFIX}", stem.trim_end_matches('-'))
}

/// The report: TOML tables, with every remark in a comment.
#[must_use]
pub fn render(suggestions: &Suggestions) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# SLOs suggested by `autumn slo suggest` from {} request(s). Each one leaves at least\n\
         # half of its error budget unspent on that traffic.",
        suggestions.requests
    );
    if suggestions.skipped > 0 {
        let _ = writeln!(
            out,
            "# ({} line(s) without a route, a status and a latency skipped)",
            suggestions.skipped
        );
    }
    for grade in &suggestions.grades {
        let Grade { slo, tally } = grade;
        let (bad, sli, threshold) = match &slo.sli {
            Sli::Availability { .. } => ("failed (5xx)".to_owned(), "availability", None),
            Sli::Latency { threshold_ms, .. } => (
                format!("over {threshold_ms} ms"),
                "latency",
                Some(threshold_ms),
            ),
        };
        let _ = write!(
            out,
            "\n# {} request(s), {} {bad}: {:.0}% of the error budget.\n\
             [[slo]]\nname = \"{}\"\nobjective = {}\nsli = \"{sli}\"\n",
            tally.total,
            tally.bad,
            grade.budget_spent() * 100.0,
            slo.name,
            percent(slo.objective_ppm),
        );
        // `validate` refuses a route with a quote, a backslash or a control
        // character, so it needs no escape.
        if let Some(route) = slo.route() {
            let _ = writeln!(out, "route = \"{route}\"");
        }
        if let Some(threshold) = threshold {
            let _ = writeln!(out, "threshold_ms = {threshold}");
        }
    }
    if !suggestions.notes.is_empty() {
        let _ = writeln!(out, "\n# Not suggested:");
        for note in &suggestions.notes {
            let _ = writeln!(out, "# - {note}");
        }
    }
    out
}

/// Suggests SLOs from the log at `log` (`-` reads standard input), next to
/// the ones `autumn.toml` declares. Returns the process exit code.
#[must_use]
pub fn run(log: &Path, routes: usize) -> i32 {
    check::load_slos().map_or(1, |slos| run_with(&slos, log, routes))
}

/// [`run`] with the declared SLOs already read.
#[must_use]
pub fn run_with(declared: &[Slo], log: &Path, routes: usize) -> i32 {
    let (source, result) = check::read_log(log, |reader| suggest(declared, routes, reader));
    let suggestions = match result {
        Ok(suggestions) => suggestions,
        Err(e) => {
            eprintln!("Error: cannot read the log {source}: {e}");
            return 1;
        }
    };
    if suggestions.requests == 0 {
        eprintln!("{}", check::no_request(&source));
        return 1;
    }
    // The output is often redirected to a file, so a failed write is an error.
    if let Err(e) = std::io::stdout().write_all(render(&suggestions).as_bytes()) {
        eprintln!("Error: cannot write the suggestions: {e}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests;
