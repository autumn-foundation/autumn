//! `autumn slo replay`: run the generated burn-rate alerts over a request
//! log and show when each one would have fired.
//!
//! `autumn slo generate` writes three multiwindow burn-rate alerts per SLO
//! ([`BURN_WINDOWS`]). Whether they are tuned well only shows during an
//! incident, and by then Prometheus may not have the history. The access log
//! usually does. This command reads it, counts the bad and all events of
//! each SLO per minute (with the scope of [`check::classify`]), and evaluates
//! every alert at the end of each minute the way the rule does:
//!
//! ```text
//! error ratio over the long window  > budget × factor
//! and
//! error ratio over the short window > budget × factor
//! ```
//!
//! The log is taken as the app's whole history, as right after a deploy: a
//! window counts only the minutes the log holds. An alert is evaluated from
//! the minute its short window is covered; a firing that starts before the
//! long window is covered is marked as such. The counts are exact integers;
//! the minute grid stands in for Prometheus's evaluation interval.
//!
//! Exit codes: `0` no page alert would have fired, `2` at least one would
//! have, `1` the configuration or the log could not be read, or the log has
//! no timestamped request.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::BufRead;
use std::path::Path;

use autumn_web::slo::{BURN_WINDOWS, BurnWindow, PPM, Slo, format_decimal};

use super::check::{self, Scope};
use crate::canary_verdict::{is_pretty_continuation, strip_ansi};

/// The exit code for a log on which a page alert would have fired.
pub const EXIT_PAGED: i32 = 2;

/// The longest log span replayed: 31 days of minutes. A longer span is
/// almost always one line with a wrong clock, and the replay keeps one
/// counter per minute.
pub const MAX_SPAN_MINUTES: i64 = 31 * 24 * 60;

/// The minutes in a Prometheus duration of [`BURN_WINDOWS`] (`5m`, `1h`,
/// `3d`).
#[must_use]
pub fn window_minutes(duration: &str) -> Option<i64> {
    let (number, unit) = duration.split_at(duration.len().checked_sub(1)?);
    let number: i64 = number.parse().ok().filter(|n| *n > 0)?;
    let scale = match unit {
        "m" => 1,
        "h" => 60,
        "d" => 24 * 60,
        _ => return None,
    };
    number.checked_mul(scale)
}

/// The time of one log line, from the `timestamp` field of a JSON event or
/// the leading timestamp of a text event.
#[must_use]
pub fn timestamp(line: &str) -> Option<jiff::Timestamp> {
    if line.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        return value.get("timestamp")?.as_str()?.parse().ok();
    }
    let plain = if line.contains('\u{1b}') {
        std::borrow::Cow::Owned(strip_ansi(line))
    } else {
        std::borrow::Cow::Borrowed(line)
    };
    plain.split_whitespace().next()?.parse().ok()
}

/// A stretch of minutes in which one alert fired.
#[derive(Debug, Clone, PartialEq)]
pub struct Firing {
    /// When it fired, in minutes since the Unix epoch: the end of the first
    /// minute whose events took it over the threshold.
    pub start: i64,
    /// When it stopped firing (the end of the first quiet minute), or
    /// `None` when it was still firing at the end of the log.
    pub end: Option<i64>,
    /// The highest burn rate of the long window while it fired.
    pub peak_burn: f64,
    /// Whether it started before the log covered the long window.
    pub partial_window: bool,
}

/// One alert of one SLO, replayed.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertReplay {
    pub window: BurnWindow,
    /// Whether the log covers the short window, so the alert was evaluated
    /// at least once.
    pub evaluated: bool,
    pub firings: Vec<Firing>,
}

/// One SLO and its replayed alerts.
#[derive(Debug, Clone, PartialEq)]
pub struct SloReplay {
    pub slo: Slo,
    /// Events in the SLO's scope.
    pub events: u64,
    /// The bad events among them.
    pub bad: u64,
    pub alerts: Vec<AlertReplay>,
}

/// Every SLO replayed against one log.
#[derive(Debug, Clone, PartialEq)]
pub struct Replay {
    pub slos: Vec<SloReplay>,
    /// Timestamped request lines read.
    pub requests: u64,
    /// Request lines without a timestamp, left out of the replay.
    pub untimed: u64,
    /// Lines that were not a request.
    pub skipped: u64,
    /// The first and the last minute of the log.
    pub span: Option<(i64, i64)>,
}

impl Replay {
    /// Whether any alert with severity `page` would have fired.
    #[must_use]
    pub fn paged(&self) -> bool {
        self.slos
            .iter()
            .flat_map(|s| &s.alerts)
            .any(|alert| alert.window.severity == "page" && !alert.firings.is_empty())
    }
}

/// Why a log could not be replayed.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(
        "the log spans {minutes} minutes, more than the {MAX_SPAN_MINUTES} the replay covers; \
         cut it to the incident, or check for a line with a wrong clock"
    )]
    TooLong { minutes: i64 },
}

/// The bad and all events of every SLO in one minute.
type Minute = Vec<(u64, u64)>;

/// Replays the burn-rate alerts of `slos` over every request in `reader`.
///
/// # Errors
///
/// The reader's I/O error, or [`ReplayError::TooLong`].
pub fn replay(slos: &[Slo], reader: impl BufRead) -> Result<Replay, ReplayError> {
    let mut minutes: BTreeMap<i64, Minute> = BTreeMap::new();
    let (mut requests, mut untimed, mut skipped) = (0u64, 0u64, 0u64);
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || is_pretty_continuation(trimmed) {
            continue;
        }
        let Some(request) = check::parse_request(trimmed) else {
            skipped = skipped.saturating_add(1);
            continue;
        };
        let Some(at) = timestamp(trimmed) else {
            untimed = untimed.saturating_add(1);
            continue;
        };
        requests = requests.saturating_add(1);
        let minute = minutes
            .entry(at.as_second().div_euclid(60))
            .or_insert_with(|| vec![(0, 0); slos.len()]);
        for (counts, slo) in minute.iter_mut().zip(slos) {
            if let Some(bad) = check::classify(slo, &request) {
                counts.0 += u64::from(bad);
                counts.1 += 1;
            }
        }
    }
    let span = minutes
        .first_key_value()
        .zip(minutes.last_key_value())
        .map(|((&first, _), (&last, _))| (first, last));
    if let Some((first, last)) = span
        && last - first >= MAX_SPAN_MINUTES
    {
        return Err(ReplayError::TooLong {
            minutes: last - first + 1,
        });
    }
    let slos = slos
        .iter()
        .enumerate()
        .map(|(index, slo)| replay_slo(slo, index, &minutes, span))
        .collect();
    Ok(Replay {
        slos,
        requests,
        untimed,
        skipped,
        span,
    })
}

/// Replays the alerts of the SLO at `index`.
fn replay_slo(
    slo: &Slo,
    index: usize,
    minutes: &BTreeMap<i64, Minute>,
    span: Option<(i64, i64)>,
) -> SloReplay {
    let Some((first, last)) = span else {
        return SloReplay {
            slo: slo.clone(),
            events: 0,
            bad: 0,
            alerts: BURN_WINDOWS
                .iter()
                .map(|&window| AlertReplay {
                    window,
                    evaluated: false,
                    firings: Vec::new(),
                })
                .collect(),
        };
    };
    // Prefix sums over the dense minute range: `bad[i]` and `all[i]` hold
    // the events of the first `i` minutes.
    let len = usize::try_from(last - first + 1).unwrap_or(0);
    let (mut bad, mut all) = (vec![0u64; len + 1], vec![0u64; len + 1]);
    for i in 0..len {
        let at = first + i64::try_from(i).unwrap_or(i64::MAX);
        let (b, a) = minutes.get(&at).map_or((0, 0), |m| m[index]);
        bad[i + 1] = bad[i] + b;
        all[i + 1] = all[i] + a;
    }
    let alerts = BURN_WINDOWS
        .iter()
        .map(|&window| replay_alert(slo, window, first, &bad, &all))
        .collect();
    SloReplay {
        slo: slo.clone(),
        events: all[len],
        bad: bad[len],
        alerts,
    }
}

/// Evaluates one alert at every minute of the prefix sums.
fn replay_alert(
    slo: &Slo,
    window: BurnWindow,
    first: i64,
    bad: &[u64],
    all: &[u64],
) -> AlertReplay {
    let len = bad.len() - 1;
    let to_len = |minutes: Option<i64>| {
        minutes
            .and_then(|m| usize::try_from(m).ok())
            .unwrap_or(usize::MAX)
    };
    let long = to_len(window_minutes(window.long));
    let short = to_len(window_minutes(window.short));
    // The window of `w` minutes that ends with minute `i` (0-based).
    let over = |i: usize, w: usize| {
        let from = (i + 1).saturating_sub(w);
        (bad[i + 1] - bad[from], all[i + 1] - all[from])
    };
    let budget = u128::from(slo.budget_ppm());
    let factor = u128::from(window.factor_tenths);
    // `bad / all > budget_ppm × factor_tenths / 10 / PPM`, exactly.
    let burning = |(b, a): (u64, u64)| {
        a > 0 && u128::from(b) * u128::from(PPM) * 10 > budget * factor * u128::from(a)
    };
    let burn_rate = |(b, a): (u64, u64)| {
        #[allow(clippy::cast_precision_loss, reason = "a display ratio")]
        let ratio = b as f64 / a as f64;
        ratio * f64::from(PPM) / f64::from(slo.budget_ppm())
    };
    let mut firings: Vec<Firing> = Vec::new();
    let mut open: Option<Firing> = None;
    for i in short.saturating_sub(1)..len {
        let long_counts = over(i, long);
        // The evaluation counts every event of minute `i`, so it happens at
        // the end of that minute.
        let at = first + i64::try_from(i).unwrap_or(i64::MAX) + 1;
        if burning(long_counts) && burning(over(i, short)) {
            let burn = burn_rate(long_counts);
            let firing = open.get_or_insert(Firing {
                start: at,
                end: None,
                peak_burn: burn,
                partial_window: i + 1 < long,
            });
            firing.peak_burn = firing.peak_burn.max(burn);
        } else if let Some(mut firing) = open.take() {
            firing.end = Some(at);
            firings.push(firing);
        }
    }
    firings.extend(open);
    AlertReplay {
        window,
        evaluated: len >= short,
        firings,
    }
}

/// A minute as `2026-12-13 10:42Z`.
fn clock(minute: i64) -> String {
    minute
        .checked_mul(60)
        .and_then(|s| jiff::Timestamp::from_second(s).ok())
        .map_or_else(
            || minute.to_string(),
            |t| t.strftime("%Y-%m-%d %H:%MZ").to_string(),
        )
}

/// A count of minutes as `3d2h`, `6h12m` or `23m`.
fn duration(minutes: i64) -> String {
    let (days, hours, mins) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    match (days, hours) {
        (0, 0) => format!("{mins}m"),
        (0, _) => format!("{hours}h{mins}m"),
        _ => format!("{days}d{hours}h"),
    }
}

/// The human report.
#[must_use]
pub fn render(replay: &Replay, source: &str) -> String {
    let mut out = String::new();
    let span = replay.span.map_or_else(String::new, |(first, last)| {
        format!(
            ", {} to {}, {}",
            clock(first),
            clock(last + 1),
            duration(last - first + 1)
        )
    });
    let _ = writeln!(
        out,
        "\u{1F342} SLO alert replay: {source} ({} request(s){span})",
        replay.requests
    );
    if replay.untimed > 0 {
        let _ = writeln!(
            out,
            "   ({} request(s) without a timestamp left out)",
            replay.untimed
        );
    }
    if replay.skipped > 0 {
        let _ = writeln!(out, "   ({} non-request line(s) skipped)", replay.skipped);
    }
    for slo in &replay.slos {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "   {}  {}, objective {}%, {} event(s), {} bad",
            slo.slo.name,
            Scope(&slo.slo),
            format_decimal(u64::from(slo.slo.objective_ppm), 4),
            slo.events,
            slo.bad,
        );
        for alert in &slo.alerts {
            render_alert(&mut out, alert);
        }
    }
    let _ = writeln!(out);
    if replay.paged() {
        let _ = writeln!(out, "\u{1F4DF} A page alert would have fired.");
    } else {
        let _ = writeln!(out, "\u{2705} No page alert would have fired.");
    }
    out
}

/// The lines of one alert.
fn render_alert(out: &mut String, alert: &AlertReplay) {
    let window = alert.window;
    let head = format!(
        "{:<6} {:>5}x {:<7}",
        window.severity,
        format_decimal(u64::from(window.factor_tenths), 1),
        format!("{}/{}", window.long, window.short),
    );
    if !alert.evaluated {
        let _ = writeln!(
            out,
            "     {head} not evaluated: the log is shorter than {}",
            window.short
        );
        return;
    }
    if alert.firings.is_empty() {
        let _ = writeln!(out, "     {head} quiet");
        return;
    }
    for firing in &alert.firings {
        let end = firing.end.map_or_else(
            || "still firing at the end of the log".to_owned(),
            |end| format!("resolved {} ({})", clock(end), duration(end - firing.start)),
        );
        let partial = if firing.partial_window {
            format!(" (log shorter than {} then)", window.long)
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "     {head} FIRED {}, {end}, peak {:.1}x{partial}",
            clock(firing.start),
            firing.peak_burn,
        );
    }
}

/// Replays the SLOs of `autumn.toml` over the log at `log` (`-` reads
/// standard input). Returns the process exit code.
#[must_use]
pub fn run(log: &Path) -> i32 {
    check::load_slos().map_or(1, |slos| run_with(&slos, log))
}

/// [`run`] with the SLOs already read.
#[must_use]
pub fn run_with(slos: &[Slo], log: &Path) -> i32 {
    if slos.is_empty() {
        eprintln!("Error: autumn.toml declares no [[slo]] table; see docs/guide/slo.md");
        return 1;
    }
    let (source, result) = check::read_log(log, |reader| replay(slos, reader));
    let replay = match result {
        Ok(replay) => replay,
        Err(e) => {
            eprintln!("Error: cannot replay the log {source}: {e}");
            return 1;
        }
    };
    if replay.requests == 0 {
        eprintln!(
            "Error: the log {source} holds no timestamped request (expected Autumn access-log \
             lines with `timestamp`, `route`, `status` and `duration_ms`)"
        );
        return 1;
    }
    print!("{}", render(&replay, &source));
    if replay.paged() { EXIT_PAGED } else { 0 }
}

#[cfg(test)]
mod tests;
