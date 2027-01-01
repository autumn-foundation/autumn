//! `autumn drain replay`: the requests of an access log that a restart would
//! have cut off.
//!
//! On the stop signal the app first turns `/ready` off and waits
//! `server.prestop_grace_secs`. Then it stops accepting and gives the running
//! requests `server.shutdown_timeout_secs` to finish. The platform can end
//! that earlier: it kills the process some time after the signal, whatever
//! still runs. What is left is the drain window.
//!
//! The access log says when each request started and ended. So a request is
//! cut when it runs as the window opens and still runs as it closes. Only a
//! request longer than the window can be cut, and only by a restart that
//! falls in the part of it that is over by as much. The command adds up those
//! parts: together they are the share of moments at which a restart does
//! harm.
//!
//! The log is read as `autumn load-shed replay` reads it, one per replica.
//!
//! Exit codes: `0` no restart cuts a request of the log, `2` some do, `1` the
//! configuration or a log could not be read.

use std::fmt::Write as _;
use std::path::PathBuf;

use autumn_web::config::AutumnConfig;

use crate::exit::Exit;
use crate::load_shed::{
    Served, Traffic, clock, in_flight, render_head, render_rewinds, render_routes, replay_logs,
};
use crate::slo::check;

const MICROS_PER_SEC: i64 = 1_000_000;

/// How long a restart lets running requests go on, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// `server.prestop_grace_secs`.
    prestop: u64,
    /// `server.shutdown_timeout_secs`, or the value to try in its place.
    timeout: u64,
    /// When the platform kills the process, counted from the signal.
    kill_after: Option<u64>,
}

impl Window {
    /// The window of `config`, with `timeout` in place of its own when given.
    #[must_use]
    pub fn new(config: &AutumnConfig, timeout: Option<u64>, kill_after: Option<u64>) -> Self {
        Self {
            prestop: config.server.prestop_grace_secs,
            timeout: timeout.unwrap_or(config.server.shutdown_timeout_secs),
            kill_after,
        }
    }

    /// The seconds from the signal until the app has ended by itself.
    const fn full(self) -> u64 {
        self.prestop.saturating_add(self.timeout)
    }

    /// The seconds from the signal until the listener stops, or until the
    /// platform kills the process, when that comes first.
    fn grace(self) -> u64 {
        self.kill_after
            .map_or(self.prestop, |limit| limit.min(self.prestop))
    }

    /// The platform's limit, when it ends the drain before the app does.
    fn cut_short(self) -> Option<u64> {
        self.kill_after.filter(|&limit| limit < self.full())
    }

    /// The seconds a request that runs as the listener stops has left.
    fn secs(self) -> u64 {
        self.cut_short()
            .map_or(self.timeout, |limit| limit.saturating_sub(self.prestop))
    }
}

fn micros(secs: u64) -> i64 {
    i64::try_from(secs)
        .unwrap_or(i64::MAX)
        .saturating_mul(MICROS_PER_SEC)
}

/// What restarts would have cut.
#[derive(Debug, Default, PartialEq)]
pub struct Cuts {
    /// The requests that run longer than the window, sorted by start.
    requests: Vec<Served>,
    /// The share of the log's moments at which a window that opens cuts at
    /// least one, 0 to 1.
    share: f64,
    /// The most requests one restart cuts.
    worst: usize,
    /// When the window opens in that restart, in microseconds.
    worst_at: i64,
}

/// Finds the requests of `traffic` that a restart can cut when it gives
/// running ones `window` microseconds.
fn cuts(traffic: &Traffic, window: i64) -> Cuts {
    let requests: Vec<Served> = traffic
        .served
        .iter()
        .filter(|r| r.end.saturating_sub(r.start) > window)
        .copied()
        .collect();
    if requests.is_empty() {
        return Cuts::default();
    }
    // The moments at which the listener can stop and the request is cut.
    let harmful: Vec<Served> = requests
        .iter()
        .map(|r| Served {
            end: r.end - window,
            ..*r
        })
        .collect();
    let mut covered = 0i64;
    let mut until = i64::MIN;
    for moments in &harmful {
        covered += (moments.end - moments.start.max(until)).max(0);
        until = until.max(moments.end);
    }
    let (first, last) = traffic.span();
    let worst = in_flight(&harmful);
    #[allow(clippy::cast_precision_loss, reason = "a display ratio")]
    let share = covered as f64 / (last - first) as f64;
    Cuts {
        requests,
        share,
        worst: worst.peak,
        worst_at: worst.peak_at,
    }
}

/// The whole seconds a window needs for the longest request to finish.
fn needed(traffic: &Traffic) -> u64 {
    let longest = traffic.served.iter().map(|r| r.end.saturating_sub(r.start));
    u64::try_from(longest.max().unwrap_or(0))
        .unwrap_or(0)
        .div_ceil(MICROS_PER_SEC.unsigned_abs())
}

/// `1.35%`, and never `0.00%` for a share above 0.
fn percent(share: f64) -> String {
    let percent = share * 100.0;
    if percent < 0.01 {
        "under 0.01%".to_owned()
    } else {
        format!("{percent:.2}%")
    }
}

/// `2026-12-28 12:03:07.250000`, in UTC.
fn exact(micros: i64) -> String {
    format!("{}.{:06}", clock(micros), micros.rem_euclid(MICROS_PER_SEC))
}

/// The human report for one log, and whether a restart cuts anything.
#[must_use]
pub fn render(traffic: &Traffic, window: Window, source: &str) -> (String, bool) {
    let mut out = String::new();
    render_head(&mut out, "Drain replay", traffic, source);
    let secs = window.secs();
    let why = window.cut_short().map_or_else(
        || "server.shutdown_timeout_secs".to_owned(),
        |limit| {
            format!(
                "killed {limit} s after the signal, and server.prestop_grace_secs takes {} s \
                 of that",
                window.grace()
            )
        },
    );
    let _ = writeln!(
        out,
        "\n   A restart gives running requests {secs} s to finish ({why})."
    );

    let cuts = cuts(traffic, micros(secs));
    let found = !cuts.requests.is_empty();
    if found {
        render_cuts(&mut out, traffic, window, &cuts);
    } else {
        let _ = writeln!(
            out,
            "   \u{2705} No restart cuts a request of this log. The longest one needs {} s.",
            needed(traffic)
        );
    }
    if let Some(limit) = window.cut_short() {
        let _ = writeln!(
            out,
            "   \u{26A0}\u{FE0F}  The app can take {} s to stop, but the platform kills it after \
             {limit} s. A drain that lasts that long skips the on_shutdown hooks.",
            window.full()
        );
    }
    if window.kill_after.is_none() {
        let _ = writeln!(
            out,
            "   The app can take {} s to stop. Give the platform's own limit with \
             `--kill-after`: without a setting, `docker stop` kills after 10 s and Kubernetes \
             after 30 s.",
            window.full()
        );
    }
    render_rewinds(&mut out, traffic, "A restart");
    (out, found)
}

fn render_cuts(out: &mut String, traffic: &Traffic, window: Window, cuts: &Cuts) {
    let _ = writeln!(
        out,
        "   \u{274C} {} of {} request(s) ran longer than that. A drain that starts at a random \
         moment of this log cuts at least one in {} of cases:",
        cuts.requests.len(),
        traffic.served.len(),
        percent(cuts.share),
    );
    render_routes(out, traffic, &cuts.requests, |longest| {
        #[allow(clippy::cast_precision_loss, reason = "a display value")]
        let secs = longest as f64 / MICROS_PER_SEC as f64;
        format!("  (longest {secs:.1} s)")
    });
    let _ = writeln!(
        out,
        "   Worst moment for the signal: {} UTC, which cuts {}.",
        // To the microsecond: a moment earlier can miss the last request.
        exact(cuts.worst_at.saturating_sub(micros(window.grace()))),
        cuts.worst,
    );

    let timeout = window.timeout.max(needed(traffic));
    let full = window.prestop.saturating_add(timeout);
    let mut steps = Vec::new();
    if timeout > window.timeout {
        steps.push(format!("set server.shutdown_timeout_secs = {timeout}"));
    }
    if window.kill_after.is_some_and(|limit| limit < full) {
        steps.push(format!("let the platform wait {full} s after the signal"));
    }
    let _ = writeln!(
        out,
        "   To cut none of them, {}. The on_shutdown hooks share that time, so leave some room.",
        steps.join(" and ")
    );
}

/// Replays each log of `logs` (`-` reads standard input) against the drain
/// window of `autumn.toml`, with `timeout` in place of its own when given.
pub fn run(logs: &[PathBuf], timeout: Option<u64>, kill_after: Option<u64>) -> Result<(), Exit> {
    // Prints its own error.
    let config = check::load_config().ok_or_else(|| Exit::silent(1))?;
    run_with(&config, logs, timeout, kill_after)
}

/// [`run`] with the configuration already read.
pub fn run_with(
    config: &AutumnConfig,
    logs: &[PathBuf],
    timeout: Option<u64>,
    kill_after: Option<u64>,
) -> Result<(), Exit> {
    let window = Window::new(config, timeout, kill_after);
    replay_logs(config, logs, |traffic, source| {
        render(traffic, window, source)
    })
}

#[cfg(test)]
mod tests;
