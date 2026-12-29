//! `autumn maintenance plan`: when a maintenance window turns away the
//! fewest requests, from the access log.
//!
//! Maintenance mode answers every request it gates with a 503. This command
//! reads the log `autumn slo check` reads, counts per minute the requests the
//! gate would have refused, and compares every start time on a
//! [`STEP_MINUTES`] grid:
//!
//! - The scope is the gate's own: probe and actuator paths pass, and with
//!   `--readonly` so do `GET`, `HEAD`, `OPTIONS` and WebSocket upgrades.
//! - A log of [`WEEKLY_SPAN_MINUTES`] or more tells the days of the week
//!   apart. A shorter one compares times of day.
//! - A time is judged by the busiest window the log holds there, not by the
//!   average, so one quiet night (or a gap in the log) does not hide a busy
//!   one. A tie goes to the time with less traffic right after the window, for
//!   a window that runs over.
//!
//! A 503 is a bad event of an availability SLO, so each window also shows how
//! much of the 30-day error budget of each declared SLO it would spend.
//!
//! Exit codes: `0` the plan was written, `1` the configuration or the log
//! could not be read, or the log is shorter than the window.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, Write as _};
use std::path::Path;

use autumn_web::config::AutumnConfig;
use autumn_web::slo::{PPM, Sli, Slo};

use crate::exit::Exit;
use crate::log_line::LogLine;
use crate::slo::check::{self, Request};

const DAY: i64 = 24 * 60;
const WEEK: i64 = 7 * DAY;

/// The distance between two start times the plan compares.
pub const STEP_MINUTES: i64 = 5;

/// A log this long holds each time of the week twice, so the plan tells the
/// days of the week apart. Two weeks, less an hour: the first and the last
/// request of a two-week log are seldom right at its ends.
pub const WEEKLY_SPAN_MINUTES: i64 = 2 * WEEK - 60;

/// The longest log span read. A longer span is almost always one line with a
/// wrong clock, and the plan keeps one counter per minute.
pub const MAX_SPAN_MINUTES: i64 = 92 * DAY;

/// The longest window: with its overrun it fills a day.
pub const MAX_WINDOW_MINUTES: i64 = 12 * 60;

/// How many windows the plan shows by default.
pub const DEFAULT_TOP: usize = 3;

/// The days an SLO's error budget lasts.
const BUDGET_DAYS: i64 = 30;

/// The Unix epoch was a Thursday.
const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];

/// Why `--for` was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("expected a length from 1m to 12h, for example 20m or 1h30m")]
pub struct InvalidWindow;

/// Parses `--for` into whole minutes, rounded up.
///
/// # Errors
///
/// [`InvalidWindow`] for anything but a duration of 1 minute to 12 hours.
pub fn parse_window(text: &str) -> Result<i64, InvalidWindow> {
    autumn_web::task::parse_duration(text)
        .filter(|length| length.as_secs() >= 60)
        .and_then(|length| i64::try_from(length.as_secs().div_ceil(60)).ok())
        .filter(|minutes| *minutes <= MAX_WINDOW_MINUTES)
        .ok_or(InvalidWindow)
}

/// The requests maintenance mode refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    /// The actuator prefix without its last `/`; empty exempts only `/`.
    actuator: String,
    probes: Vec<String>,
    readonly: bool,
}

impl Gate {
    #[must_use]
    pub fn new(config: &AutumnConfig, readonly: bool) -> Self {
        let health = &config.health;
        Self {
            actuator: config.actuator.prefix.trim_end_matches('/').to_owned(),
            probes: [
                &health.path,
                &health.live_path,
                &health.ready_path,
                &health.startup_path,
            ]
            .map(Clone::clone)
            .to_vec(),
            readonly,
        }
    }

    /// Whether `route` is a probe or actuator path. Those pass the gate, and
    /// load shedding too.
    #[must_use]
    pub fn exempts(&self, route: &str) -> bool {
        let actuator = if self.actuator.is_empty() {
            route == "/"
        } else {
            route
                .strip_prefix(&self.actuator)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        actuator || self.probes.iter().any(|probe| probe == route)
    }

    /// Whether the gate refuses a request like this one. A line without a
    /// method counts as a write.
    fn refuses(&self, method: Option<&str>, request: &Request) -> bool {
        let read = match method {
            Some("GET" | "HEAD" | "OPTIONS") => true,
            // The gate passes a CONNECT only when it opens a WebSocket over
            // HTTP/2. The log does not say so, but such an upgrade gets a 2xx.
            Some("CONNECT") => (200..300).contains(&request.status),
            _ => false,
        };
        !(self.exempts(&request.route) || (self.readonly && read))
    }
}

/// One start time, and what the log says about a window there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Minutes from the start of the [`Plan::period`].
    pub start: i64,
    /// How many such windows the log holds.
    pub seen: u64,
    /// The refused requests of the busiest one.
    pub most: u64,
    /// The refused requests of all of them.
    pub total: u64,
    /// The most refused requests in the same length of time right after, or
    /// `None` when the log never holds all of that time.
    pub overrun: Option<u64>,
    /// The most bad events, for each of [`Plan::slos`].
    pub bad: Vec<u64>,
}

/// An availability SLO, and its events in the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    pub name: String,
    allowed_ppm: u32,
    events: u64,
}

impl Budget {
    /// The share of the 30-day error budget that `bad` events spend, at the
    /// request rate of a log of `span` minutes.
    #[allow(clippy::cast_precision_loss, reason = "a display ratio")]
    fn spent(&self, bad: u64, span: i64) -> f64 {
        if bad == 0 {
            return 0.0;
        }
        let events = self.events as f64 * (BUDGET_DAYS * DAY) as f64 / span as f64;
        bad as f64 * f64::from(PPM) / (events * f64::from(self.allowed_ppm))
    }
}

/// The windows for one log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The window length, in minutes.
    pub window: i64,
    /// [`WEEK`] or [`DAY`]: what a start time repeats over.
    pub period: i64,
    /// The best windows first. No two overlap.
    pub best: Vec<Candidate>,
    /// The start time with the most refused requests.
    pub busiest: Candidate,
    pub slos: Vec<Budget>,
    /// Timestamped request lines read.
    pub requests: u64,
    /// Request lines without a timestamp, left out.
    pub untimed: u64,
    /// Lines that were not a request.
    pub skipped: u64,
    /// The first and the last minute of the log.
    pub span: (i64, i64),
}

impl Plan {
    const fn span_minutes(&self) -> i64 {
        self.span.1 - self.span.0 + 1
    }
}

/// Why a log gives no plan.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("it holds no request with a timestamp, a route, a status and a duration_ms")]
    NoRequest,
    #[error(
        "it covers {span} minute(s), which holds no {window}-minute window that starts on a \
         {STEP_MINUTES}-minute mark"
    )]
    TooShort { span: i64, window: i64 },
    #[error(
        "it spans {minutes} minutes, more than the {MAX_SPAN_MINUTES} the plan reads; \
         cut it, or check for a line with a wrong clock"
    )]
    TooLong { minutes: i64 },
}

/// Finds the `top` quietest windows of `window` minutes in the log.
///
/// # Errors
///
/// The reader's I/O error, or a log no window can be judged from.
pub fn plan(
    gate: &Gate,
    slos: &[Slo],
    window: i64,
    top: usize,
    reader: impl BufRead,
) -> Result<Plan, PlanError> {
    let slos: Vec<&Slo> = slos
        .iter()
        .filter(|slo| matches!(slo.sli, Sli::Availability { .. }))
        .collect();
    let mut events = vec![0u64; slos.len()];
    // The refused requests of a minute, then those in the scope of each SLO.
    let mut minutes: BTreeMap<i64, Vec<u64>> = BTreeMap::new();
    let (mut requests, mut untimed, mut skipped) = (0u64, 0u64, 0u64);
    for line in reader.lines() {
        let line = line?;
        let Some(line) = LogLine::parse(&line).filter(|line| !line.is_comment()) else {
            continue;
        };
        let Some(request) = check::request(&line) else {
            skipped += 1;
            continue;
        };
        let Some(at) = line.timestamp() else {
            untimed += 1;
            continue;
        };
        requests += 1;
        let refused = u64::from(gate.refuses(line.field("method"), &request));
        let minute = minutes
            .entry(at.as_second().div_euclid(60))
            .or_insert_with(|| vec![0; slos.len() + 1]);
        minute[0] += refused;
        for (index, slo) in slos.iter().enumerate() {
            if check::classify(slo, &request).is_some() {
                events[index] += 1;
                minute[index + 1] += refused;
            }
        }
    }

    let span = minutes
        .first_key_value()
        .zip(minutes.last_key_value())
        .map(|((&first, _), (&last, _))| (first, last))
        .ok_or(PlanError::NoRequest)?;
    let length = span.1 - span.0 + 1;
    if length > MAX_SPAN_MINUTES {
        return Err(PlanError::TooLong { minutes: length });
    }
    let period = if length >= WEEKLY_SPAN_MINUTES {
        WEEK
    } else {
        DAY
    };
    let mut candidates = candidates(&Sums::new(&minutes, span, slos.len() + 1), window, period);
    let Some(busiest) = candidates.iter().max_by_key(|c| (c.most, Reverse(c.start))) else {
        return Err(PlanError::TooShort {
            span: length,
            window,
        });
    };
    let busiest = busiest.clone();

    candidates.sort_by(|a, b| {
        // `a.total / a.seen` against `b.total / b.seen`, exactly.
        let average = |x: &Candidate, y: &Candidate| u128::from(x.total) * u128::from(y.seen);
        // An overrun the log does not show ranks after every one it does.
        let rank = |c: &Candidate| (c.most, c.overrun.is_none(), c.overrun);
        rank(a)
            .cmp(&rank(b))
            .then_with(|| average(a, b).cmp(&average(b, a)))
            .then_with(|| a.start.cmp(&b.start))
    });
    let mut best: Vec<Candidate> = Vec::new();
    for candidate in candidates {
        if best.len() == top {
            break;
        }
        let overlaps = |other: &Candidate| {
            let apart = (candidate.start - other.start).rem_euclid(period);
            apart.min(period - apart) < window
        };
        if !best.iter().any(overlaps) {
            best.push(candidate);
        }
    }
    Ok(Plan {
        window,
        period,
        best,
        busiest,
        slos: slos
            .iter()
            .zip(events)
            .map(|(slo, events)| Budget {
                name: slo.name.clone(),
                allowed_ppm: slo.budget_ppm(),
                events,
            })
            .collect(),
        requests,
        untimed,
        skipped,
        span,
    })
}

/// Prefix sums over the dense minute range: row `i` holds the counts of the
/// first `i` minutes.
struct Sums {
    first: i64,
    end: i64,
    rows: Vec<Vec<u64>>,
}

impl Sums {
    fn new(minutes: &BTreeMap<i64, Vec<u64>>, (first, last): (i64, i64), width: usize) -> Self {
        let mut row = vec![0u64; width];
        let mut rows = vec![row.clone()];
        for minute in first..=last {
            if let Some(counts) = minutes.get(&minute) {
                for (sum, count) in row.iter_mut().zip(counts) {
                    *sum += count;
                }
            }
            rows.push(row.clone());
        }
        Self {
            first,
            end: last + 1,
            rows,
        }
    }

    /// The counts from minute `from` up to minute `to`, both in the log.
    fn between(&self, from: i64, to: i64) -> impl Iterator<Item = u64> + '_ {
        let row = |minute: i64| {
            let index = minute.clamp(self.first, self.end) - self.first;
            &self.rows[usize::try_from(index).unwrap_or(0)]
        };
        row(to).iter().zip(row(from)).map(|(to, from)| to - from)
    }
}

/// Every start time of the period that the log holds a whole window for.
fn candidates(sums: &Sums, window: i64, period: i64) -> Vec<Candidate> {
    let mut by_start: BTreeMap<i64, Candidate> = BTreeMap::new();
    let mut at = sums.first + (-sums.first).rem_euclid(STEP_MINUTES);
    while at + window <= sums.end {
        let counts: Vec<u64> = sums.between(at, at + window).collect();
        let overrun = (at + 2 * window <= sums.end)
            .then(|| sums.between(at + window, at + 2 * window).next())
            .flatten();
        let start = at.rem_euclid(period);
        let candidate = by_start.entry(start).or_insert_with(|| Candidate {
            start,
            seen: 0,
            most: 0,
            total: 0,
            overrun: None,
            bad: vec![0; counts.len() - 1],
        });
        candidate.seen += 1;
        candidate.most = candidate.most.max(counts[0]);
        candidate.total += counts[0];
        candidate.overrun = candidate.overrun.max(overrun);
        for (bad, count) in candidate.bad.iter_mut().zip(&counts[1..]) {
            *bad = (*bad).max(*count);
        }
        at += STEP_MINUTES;
    }
    by_start.into_values().collect()
}

/// `Sun 03:40 to 04:00`, or `03:40 to 04:00` when a day repeats.
fn label(start: i64, plan: &Plan) -> String {
    let day = if plan.period == WEEK {
        let index = usize::try_from(start / DAY).unwrap_or(0) % DAYS.len();
        format!("{} ", DAYS[index])
    } else {
        String::new()
    };
    let clock = |minute: i64| {
        let minute = minute.rem_euclid(DAY);
        format!("{:02}:{:02}", minute / 60, minute % 60)
    };
    format!("{day}{} to {}", clock(start), clock(start + plan.window))
}

/// A count of minutes as `14d`, `2d5h`, `1h30m` or `20m`.
fn duration(minutes: i64) -> String {
    let parts = [
        (minutes / DAY, "d"),
        (minutes % DAY / 60, "h"),
        (minutes % 60, "m"),
    ];
    parts
        .iter()
        .skip_while(|(count, _)| *count == 0)
        .take(2)
        .filter(|(count, _)| *count > 0)
        .map(|(count, unit)| format!("{count}{unit}"))
        .collect::<Vec<_>>()
        .concat()
}

/// The human report.
#[must_use]
pub fn render(plan: &Plan, gate: &Gate, source: &str) -> String {
    let mut out = String::new();
    let span = plan.span_minutes();
    let window = duration(plan.window);
    let _ = writeln!(
        out,
        "\u{1F342} Maintenance plan: {source} ({} request(s) over {})",
        plan.requests,
        duration(span)
    );
    if plan.untimed > 0 {
        let _ = writeln!(
            out,
            "   ({} request(s) without a timestamp left out)",
            plan.untimed
        );
    }
    if plan.skipped > 0 {
        let _ = writeln!(out, "   ({} non-request line(s) skipped)", plan.skipped);
    }
    let what = if gate.readonly {
        "writes `maintenance on --readonly`"
    } else {
        "requests `maintenance on`"
    };
    let _ = writeln!(
        out,
        "\n   The quietest {window} (UTC), by the {what} would refuse:\n"
    );
    for candidate in &plan.best {
        render_candidate(&mut out, candidate, plan, &window);
    }
    let _ = writeln!(
        out,
        "   The busiest, to compare: {}, up to {} refused.",
        label(plan.busiest.start, plan),
        plan.busiest.most
    );
    if span < DAY {
        let _ = writeln!(
            out,
            "   The log covers only {}. Times of day outside it are not judged.",
            duration(span)
        );
    } else if plan.period == DAY {
        let _ = writeln!(
            out,
            "   The log is shorter than {}, so the days of the week are not told apart.",
            duration(2 * WEEK)
        );
    }
    out
}

fn render_candidate(out: &mut String, candidate: &Candidate, plan: &Plan, window: &str) {
    #[allow(clippy::cast_precision_loss, reason = "a display ratio")]
    let average = candidate.total as f64 / candidate.seen as f64;
    let overrun = candidate.overrun.map_or_else(
        || format!("the log does not show the next {window}"),
        |overrun| format!("up to {overrun} more in the next {window}"),
    );
    let _ = writeln!(
        out,
        "   {}  up to {} refused, {average:.1} on average over {} window(s); {overrun}",
        label(candidate.start, plan),
        candidate.most,
        candidate.seen,
    );
    for (slo, &bad) in plan.slos.iter().zip(&candidate.bad) {
        let _ = writeln!(
            out,
            "       SLO {}: {:.1}% of its {BUDGET_DAYS}-day error budget",
            slo.name,
            slo.spent(bad, plan.span_minutes()) * 100.0
        );
    }
}

/// Plans a window from the log at `log` (`-` reads standard input).
pub fn run(log: &Path, window: i64, readonly: bool, top: usize) -> Result<(), Exit> {
    // Both print their own error.
    let config = check::load_config().ok_or_else(|| Exit::silent(1))?;
    let slos = check::declared(&config).ok_or_else(|| Exit::silent(1))?;
    run_with(&Gate::new(&config, readonly), &slos, log, window, top)
}

/// [`run`] with the configuration already read.
pub fn run_with(
    gate: &Gate,
    slos: &[Slo],
    log: &Path,
    window: i64,
    top: usize,
) -> Result<(), Exit> {
    let (source, result) = check::read_log(log, |reader| plan(gate, slos, window, top, reader));
    let plan = result
        .map_err(|e| Exit::failure(format!("Error: cannot plan from the log {source}: {e}")))?;
    std::io::stdout()
        .write_all(render(&plan, gate, &source).as_bytes())
        .map_err(|e| Exit::failure(format!("Error: cannot write the plan: {e}")))
}

#[cfg(test)]
mod tests;
