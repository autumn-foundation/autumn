//! `autumn load-shed replay`: how many requests of an access log the
//! load-shedding ceiling would have refused.
//!
//! The ceiling caps the requests one process runs at the same time. The
//! access log does not name that number, but it holds it: a request ends at
//! its line's `timestamp` and starts `duration_ms` before it. The command
//! puts the requests back on a time line and admits them the way the
//! load-shed layer does:
//!
//! - A request is refused when as many admitted requests as the ceiling
//!   allows are still running. A refused request takes no place.
//! - Probe and actuator paths pass and take no place.
//! - An MCP tool call logs two lines, its `POST /mcp` and the route the tool
//!   is, but takes one place, for as long as the `POST /mcp` runs. The first
//!   line has no `request_id` and spans the second, which has one. Nothing
//!   else links the two, so they are paired by time.
//! - The ceiling is the one the app resolves: `max_concurrent_requests`, the
//!   capacity contract, or the default of the profile. An adaptive limit
//!   moves, so it is replayed at both of its bounds.
//!
//! The ceiling is per process, so each `--log` is the log of one replica and
//! is judged alone.
//!
//! Memory holds about 24 bytes per request.
//!
//! Exit codes: `0` the ceiling refuses nothing, or none is set, `2` it
//! refuses at least one request, `1` the configuration or a log could not be
//! read.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, Write as _};
use std::path::{Path, PathBuf};

use autumn_web::admission::{Criticality, PartitionShares};
use autumn_web::capacity::{CapacityContract, HostProfile, resolve_admission_limit_for_profile};
use autumn_web::config::{AdmissionMode, AutumnConfig};

use crate::exit::Exit;
use crate::log_line::LogLine;
use crate::maintenance::plan::Gate;
use crate::slo::check;

/// The exit code for a limit that refuses or cuts a request of the log.
pub const EXIT_REFUSED: i32 = 2;

/// How many of the refused routes the report names.
const TOP_ROUTES: usize = 5;

/// A step back in time that one process does not log, in microseconds.
/// Requests that end together can swap lines, but only by a moment.
const REWIND_MICROS: i64 = 1_000_000;

/// How far the start of a tool call's inner request can seem to lie before
/// its outer one, in microseconds. A start is a line's `timestamp` less its
/// duration, and the line is written a moment after the duration is taken.
const START_SLACK_MICROS: i64 = 1_000;

/// How long after a tool call starts its inner request can start, in
/// microseconds. A pair that is further apart stays two requests, which
/// counts too many and never too few.
const DISPATCH_MICROS: i64 = 10_000;

const SERVICE_UNAVAILABLE: u16 = 503;

/// One request on the time line, in microseconds since the epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Served {
    pub start: i64,
    pub end: i64,
    /// An index into [`Traffic::routes`].
    pub route: usize,
}

/// The requests of one log that take a place under the ceiling.
#[derive(Debug, Default)]
pub struct Traffic {
    /// Sorted by start.
    pub served: Vec<Served>,
    /// `METHOD route` names.
    routes: Vec<String>,
    /// Requests answered `503`.
    unavailable: u64,
    /// Request lines without a timestamp, left out.
    untimed: u64,
    /// MCP tool calls, whose two lines count once.
    tool_calls: usize,
    /// Lines that were not a request.
    skipped: u64,
    /// How often the log steps back in time.
    rewinds: u64,
}

impl Traffic {
    /// When the first request starts and the last one ends.
    pub fn span(&self) -> (i64, i64) {
        let first = self.served.first().map_or(0, |r| r.start);
        let last = self.served.iter().map(|r| r.end).max().unwrap_or(0);
        (first, last)
    }
}

/// Why a log cannot be replayed.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(
        "it holds no request with a timestamp, a route, a status and a duration_ms \
         (probe and actuator paths do not count)"
    )]
    NoRequest,
}

/// Reads the requests the ceiling counts.
///
/// # Errors
///
/// The reader's I/O error, or a log without such a request.
pub fn read(gate: &Gate, reader: impl BufRead) -> Result<Traffic, ReplayError> {
    let mut traffic = Traffic::default();
    let mut routes: HashMap<String, usize> = HashMap::new();
    let mut latest = i64::MIN;
    // The requests that can be the outer line of a tool call.
    let mut outer = Vec::new();
    // The requests that can be the inner one.
    let mut inner = Vec::new();
    for line in reader.lines() {
        let line = line?;
        let Some(line) = LogLine::parse(&line).filter(|line| !line.is_comment()) else {
            continue;
        };
        let Some(request) = check::request(&line) else {
            traffic.skipped += 1;
            continue;
        };
        if gate.exempts(&request.route) {
            continue;
        }
        let Some(at) = line.timestamp() else {
            traffic.untimed += 1;
            continue;
        };
        let end = at.as_microsecond();
        if end < latest.saturating_sub(REWIND_MICROS) {
            traffic.rewinds += 1;
            latest = end;
        }
        latest = latest.max(end);
        let unavailable = request.status == SERVICE_UNAVAILABLE;
        traffic.unavailable += u64::from(unavailable);
        let method = line.field("method");
        // A shed call never got as far as its inner request.
        let list = if line.field("request_id").is_some() {
            &mut inner
        } else if method == Some("POST") && !unavailable {
            &mut outer
        } else {
            &mut traffic.served
        };
        let name = match method {
            Some(method) => format!("{method} {}", request.route),
            None => request.route,
        };
        let next = routes.len();
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a float cast saturates, and so does the subtraction"
        )]
        let micros = (request.ms * 1000.0).round() as i64;
        list.push(Served {
            start: end.saturating_sub(micros),
            end,
            route: *routes.entry(name).or_insert(next),
        });
    }
    inner.sort_unstable();
    traffic.tool_calls = join_tool_calls(&mut outer, &mut inner);
    traffic.served.append(&mut outer);
    traffic.served.append(&mut inner);
    if traffic.served.is_empty() {
        return Err(ReplayError::NoRequest);
    }
    traffic.served.sort_unstable();
    traffic.routes = vec![String::new(); routes.len()];
    for (name, index) in routes {
        traffic.routes[index] = name;
    }
    Ok(traffic)
}

/// Makes one request of each tool call: the time of its `outer` line, which
/// holds the place, and the route of its `inner` one. `inner` is sorted by
/// start. Returns how many calls it joined.
fn join_tool_calls(outer: &mut [Served], inner: &mut Vec<Served>) -> usize {
    let mut taken = vec![false; inner.len()];
    let mut joined = 0;
    // The call that ends first has the fewest inner requests to choose from.
    outer.sort_unstable_by_key(|call| call.end);
    for call in outer {
        let from = call.start.saturating_sub(START_SLACK_MICROS);
        let until = call.start.saturating_add(DISPATCH_MICROS).min(call.end);
        let first = inner.partition_point(|request| request.start < from);
        // The longest one fits the call best.
        let found = (first..inner.len())
            .take_while(|&i| inner[i].start <= until)
            .filter(|&i| !taken[i] && inner[i].end <= call.end)
            .max_by_key(|&i| inner[i].end - inner[i].start);
        if let Some(i) = found {
            taken[i] = true;
            call.route = inner[i].route;
            joined += 1;
        }
    }
    let mut taken = taken.into_iter();
    inner.retain(|_| taken.next() != Some(true));
    joined
}

/// How many requests ran at the same time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InFlight {
    pub peak: usize,
    /// When the peak was first reached.
    pub peak_at: i64,
    /// This many or fewer for 99% of the time the log covers.
    pub usual: usize,
}

/// Measures the requests in flight, with no ceiling. `served` is sorted by
/// start.
pub fn in_flight(served: &[Served]) -> InFlight {
    let mut now = served.first().map_or(0, |request| request.start);
    let (mut peak, mut peak_at) = (0, now);
    // The microseconds spent at each count.
    let mut time: Vec<i64> = vec![0];
    // The ends of the running requests. None is before `now`.
    let mut running: BinaryHeap<Reverse<i64>> = BinaryHeap::new();
    for request in served {
        while let Some(end) = pop_ended(&mut running, request.start) {
            time[running.len() + 1] += end - now;
            now = end;
        }
        time[running.len()] += request.start - now;
        now = request.start;
        running.push(Reverse(request.end));
        if running.len() == time.len() {
            time.push(0);
        }
        if running.len() > peak {
            (peak, peak_at) = (running.len(), now);
        }
    }
    while let Some(end) = pop_ended(&mut running, i64::MAX) {
        time[running.len() + 1] += end - now;
        now = end;
    }
    let all: i128 = time.iter().map(|&t| i128::from(t)).sum();
    let mut so_far = 0i128;
    let usual = time.iter().position(|&t| {
        so_far += i128::from(t);
        so_far * 100 >= all * 99
    });
    InFlight {
        peak,
        peak_at,
        usual: usual.unwrap_or(peak),
    }
}

/// Takes out the request that ends first, if it ends by `at`.
fn pop_ended(running: &mut BinaryHeap<Reverse<i64>>, at: i64) -> Option<i64> {
    let Reverse(end) = *running.peek()?;
    if end > at {
        return None;
    }
    running.pop();
    Some(end)
}

/// The requests a layer that admits `places` at a time refuses.
fn refused(served: &[Served], places: usize) -> Vec<Served> {
    let mut running: BinaryHeap<Reverse<i64>> = BinaryHeap::new();
    let mut refused = Vec::new();
    for request in served {
        while pop_ended(&mut running, request.start).is_some() {}
        if running.len() < places {
            running.push(Reverse(request.end));
        } else {
            refused.push(*request);
        }
    }
    refused
}

/// The limits to replay, lowest first, and where they come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ceiling {
    /// Empty when no ceiling is set. Two for an adaptive limit: its bounds.
    /// The last one decides the verdict: a request it refuses is refused
    /// wherever the limit stands.
    pub limits: Vec<usize>,
    pub source: String,
    shares: PartitionShares,
}

impl Ceiling {
    /// The ceiling the app resolves from `config`, or `limit` in its place.
    ///
    /// # Errors
    ///
    /// A `[server.admission]` value that boot refuses.
    pub fn new(config: &AutumnConfig, limit: Option<usize>) -> Result<Self, Exit> {
        let server = &config.server;
        let refuse = |e| Exit::failure(format!("Error: invalid [server.admission]: {e}"));
        let shares = server.admission.partition_shares().map_err(refuse)?;
        if let Some(limit) = limit {
            return Ok(Self {
                limits: vec![limit],
                source: "--limit".to_owned(),
                shares,
            });
        }
        let contract = server
            .capacity_contract
            .as_deref()
            .filter(|path| !path.is_empty())
            .map(Path::new);
        // The app compares the contract's host with its own. This machine is
        // not the server, so the contract is taken at its word.
        let host = contract
            .and_then(|path| CapacityContract::load(path).ok())
            .map_or_else(HostProfile::detect, |contract| contract.host);
        let resolved = resolve_admission_limit_for_profile(
            server.max_concurrent_requests,
            contract,
            &host,
            config.profile_admission_default(),
            config.profile.as_deref(),
        );
        if server.admission.mode == AdmissionMode::Adaptive {
            let bounds = server
                .admission
                .limit_bounds(resolved.limit())
                .map_err(refuse)?;
            return Ok(Self {
                limits: vec![bounds.min(), bounds.max()],
                source: "adaptive".to_owned(),
                shares,
            });
        }
        Ok(Self {
            limits: resolved.limit().into_iter().collect(),
            source: resolved.source().to_owned(),
            shares,
        })
    }

    /// The requests of criticality `default` that `limit` admits at a time.
    fn places(&self, limit: usize) -> usize {
        self.shares.threshold(Criticality::Default, limit)
    }

    /// The lowest limit that admits `peak` requests at a time. `None` when
    /// the share of criticality `default` is 0.
    fn lowest(&self, peak: usize) -> Option<usize> {
        // A share is at least 1 in 1000.
        (peak..=peak.saturating_mul(1000)).find(|&limit| self.places(limit) >= peak)
    }
}

/// `2026-12-28 12:03:07`, in UTC.
pub fn clock(micros: i64) -> String {
    jiff::Timestamp::from_microsecond(micros).map_or_else(
        |_| "-".to_owned(),
        |at| at.strftime("%Y-%m-%d %H:%M:%S").to_string(),
    )
}

/// The first lines of a report on one log: what it covers and what was left
/// out.
pub fn render_head(out: &mut String, title: &str, traffic: &Traffic, source: &str) {
    let served = &traffic.served;
    let (first, last) = traffic.span();
    let _ = writeln!(
        out,
        "\u{1F342} {title}: {source} ({} request(s), {} to {} UTC)",
        served.len(),
        clock(first),
        clock(last),
    );
    let tool_calls = u64::try_from(traffic.tool_calls).unwrap_or(u64::MAX);
    for (count, what) in [
        (
            tool_calls,
            "MCP tool call(s) logged twice, paired by time and counted once",
        ),
        (traffic.untimed, "request(s) without a timestamp left out"),
        (traffic.skipped, "non-request line(s) skipped"),
    ] {
        if count > 0 {
            let _ = writeln!(out, "   ({count} {what})");
        }
    }
}

/// Says so when the log looks like the log of several replicas. `per` is what
/// each replica has for itself.
pub fn render_rewinds(out: &mut String, traffic: &Traffic, per: &str) {
    if traffic.rewinds > 0 {
        let _ = writeln!(
            out,
            "   \u{26A0}\u{FE0F}  The log goes back in time {} time(s), so it is likely the log of \
             several replicas. {per} is per replica: give each its own `--log`.",
            traffic.rewinds
        );
    }
}

/// The human report for one log, and whether the ceiling refuses anything.
#[must_use]
pub fn render(traffic: &Traffic, ceiling: &Ceiling, source: &str) -> (String, bool) {
    let mut out = String::new();
    let served = &traffic.served;
    render_head(&mut out, "Load-shed replay", traffic, source);
    let in_flight = in_flight(served);
    let _ = writeln!(
        out,
        "\n   In flight: {} at the peak ({}), {} or fewer for 99% of the time.",
        in_flight.peak,
        clock(in_flight.peak_at),
        in_flight.usual,
    );

    let mut exceeded = false;
    for &limit in &ceiling.limits {
        let refused = refused(served, ceiling.places(limit));
        exceeded = !refused.is_empty();
        render_limit(&mut out, traffic, limit, &ceiling.source, &refused);
    }
    if ceiling.limits.is_empty() {
        let _ = writeln!(
            out,
            "   No ceiling is set here. Try one with `--limit`, or set `AUTUMN_ENV=prod` to \
             read the ceiling of the prod profile."
        );
    }
    match ceiling.lowest(in_flight.peak) {
        Some(limit) => {
            let _ = writeln!(
                out,
                "   The lowest ceiling that refuses none of these requests: {limit}."
            );
        }
        None => {
            let _ = writeln!(
                out,
                "   [server.admission.partitions] default = 0 refuses every request at any ceiling."
            );
        }
    }
    if traffic.unavailable > 0 {
        let _ = writeln!(
            out,
            "   {} of the answers are already 503. If a ceiling refused them, the real peak was \
             higher.",
            traffic.unavailable
        );
    }
    render_rewinds(&mut out, traffic, "The ceiling");
    (out, exceeded)
}

fn render_limit(
    out: &mut String,
    traffic: &Traffic,
    limit: usize,
    source: &str,
    refused: &[Served],
) {
    let (Some(first), Some(last)) = (refused.first(), refused.last()) else {
        let _ = writeln!(out, "   \u{2705} Ceiling {limit} ({source}): refuses none.");
        return;
    };
    let all = traffic.served.len();
    #[allow(clippy::cast_precision_loss, reason = "a display ratio")]
    let percent = refused.len() as f64 * 100.0 / all as f64;
    let _ = writeln!(
        out,
        "   \u{274C} Ceiling {limit} ({source}): refuses {} of {all} request(s), {percent:.2}%, \
         from {} to {}:",
        refused.len(),
        clock(first.start),
        clock(last.start),
    );
    render_routes(out, traffic, refused, |_| String::new());
}

/// Counts `requests` by route and names the routes with the most. `note` adds
/// to a route's line what it makes of the longest request there, in
/// microseconds.
pub fn render_routes(
    out: &mut String,
    traffic: &Traffic,
    requests: &[Served],
    note: impl Fn(i64) -> String,
) {
    let mut tally = vec![(0u64, 0i64); traffic.routes.len()];
    for request in requests {
        let (count, longest) = &mut tally[request.route];
        *count += 1;
        *longest = (*longest).max(request.end.saturating_sub(request.start));
    }
    let mut routes: Vec<(u64, &str, i64)> = tally
        .into_iter()
        .zip(&traffic.routes)
        .filter(|((count, _), _)| *count > 0)
        .map(|((count, longest), name)| (count, name.as_str(), longest))
        .collect();
    routes.sort_by_key(|&(count, name, _)| (Reverse(count), name));
    for &(count, name, longest) in routes.iter().take(TOP_ROUTES) {
        let _ = writeln!(out, "      {count:>8}  {name}{}", note(longest));
    }
    if let Some(more) = routes.len().checked_sub(TOP_ROUTES).filter(|&n| n > 0) {
        let _ = writeln!(out, "      and {more} more route(s)");
    }
}

/// Replays each log of `logs` (`-` reads standard input) against the
/// ceiling of `autumn.toml`, or against `limit`.
pub fn run(logs: &[PathBuf], limit: Option<usize>) -> Result<(), Exit> {
    // Prints its own error.
    let config = check::load_config().ok_or_else(|| Exit::silent(1))?;
    run_with(&config, logs, limit)
}

/// [`run`] with the configuration already read.
pub fn run_with(config: &AutumnConfig, logs: &[PathBuf], limit: Option<usize>) -> Result<(), Exit> {
    let ceiling = Ceiling::new(config, limit)?;
    replay_logs(config, logs, |traffic, source| {
        render(traffic, &ceiling, source)
    })
}

/// Reads each log of `logs`, prints the report `judge` makes of it, and exits
/// with [`EXIT_REFUSED`] when it finds one of them wanting.
pub fn replay_logs(
    config: &AutumnConfig,
    logs: &[PathBuf],
    judge: impl Fn(&Traffic, &str) -> (String, bool),
) -> Result<(), Exit> {
    let gate = Gate::new(config, false);
    let mut report = String::new();
    let mut failed = false;
    for log in logs {
        let (source, traffic) = check::read_log(log, |reader| read(&gate, reader));
        let traffic = traffic
            .map_err(|e| Exit::failure(format!("Error: cannot replay the log {source}: {e}")))?;
        let (text, found) = judge(&traffic, &source);
        if !report.is_empty() {
            report.push('\n');
        }
        report.push_str(&text);
        failed |= found;
    }
    std::io::stdout()
        .write_all(report.as_bytes())
        .map_err(|e| Exit::failure(format!("Error: cannot write the report: {e}")))?;
    Exit::check(if failed { EXIT_REFUSED } else { 0 })
}

#[cfg(test)]
mod tests;
