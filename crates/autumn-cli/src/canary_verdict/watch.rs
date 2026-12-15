//! `autumn canary watch`: stop a bad canary as soon as the evidence is in,
//! while its log is still being written.
//!
//! [`super::run`] judges two finished logs. A controller that wants an answer
//! during the bake cannot rerun it on a growing log every minute: each look
//! is another chance of a false alarm, and after enough looks a healthy
//! canary is rolled back by chance alone. This command reads the canary's log
//! as a stream (a file, or `-` for `kubectl logs -f … | autumn canary watch`)
//! and runs *anytime-valid* tests: the chance that a healthy canary ever
//! raises the alarm, however long the stream runs and however often it is
//! looked at, stays under `--significance`.
//!
//! Each canary request is two coin flips:
//!
//! - *slow*: it took longer than stable's `--slow-quantile` latency (p95 by
//!   default);
//! - *failed*: it answered `5xx` (only when stable's log carries `status`).
//!
//! A healthy canary flips each coin at stable's rate. [`Sequential`] keeps a
//! likelihood ratio of "the canary's rate is higher" against stable's rate,
//! mixed over a grid of higher rates. Under a canary no worse than stable the
//! ratio is a nonnegative supermartingale that starts at 1, so by Ville's
//! inequality it reaches `1 / alpha` with probability at most `alpha`. The
//! command stops on the first line that takes it there.
//!
//! Stable's rates are themselves estimates, so each test takes an upper
//! confidence bound on its rate rather than the rate itself: the one-sided
//! Dvoretzky-Kiefer-Wolfowitz bound for the slow rate (the threshold is read
//! from the same data, and the bound holds at every threshold at once), and
//! the Chernoff (Bernoulli KL) bound for the error rate. Each test gets an
//! equal share of `--significance`, and each spends half its share on the
//! bound and half on the sequential test.
//!
//! Exit codes: `2` the canary was shown slower or failing more (the alarm),
//! `0` the stream ended (or `--max-requests` was reached) without an alarm,
//! `1` an input could not be read. An exit `0` says the canary was not shown
//! worse, not that it was shown as good.

use std::fmt::{self, Write as _};
use std::io::BufRead;
use std::path::Path;

use autumn_sketch::quantiles::DdSketch;

use super::{EXIT_SLOWER, errors, is_pretty_continuation, latency_ms, status_code};

/// The higher rates the mixture bets on, as multiples of stable's rate.
const RATIOS: [f64; 10] = [1.25, 1.5, 2.0, 3.0, 5.0, 10.0, 20.0, 50.0, 100.0, 1000.0];

/// Options for `autumn canary watch`.
pub struct WatchOptions<'a> {
    /// Request log of the stable version: a file, a pipe, or `-` for
    /// standard input. It is read once.
    pub baseline: &'a Path,
    /// Request log of the canary. `-` reads standard input.
    pub candidate: &'a Path,
    /// The chance that a canary drawn from stable's distribution ever raises
    /// the alarm.
    pub significance: f64,
    /// The stable latency quantile above which a request counts as slow.
    pub slow_quantile: f64,
    /// Relative accuracy of the sketch that finds the slow threshold.
    pub accuracy: f64,
    /// Stop without an alarm after this many canary requests.
    pub max_requests: Option<u64>,
    /// Canary requests read but not tested at the start of the stream (cold
    /// caches, connection pools filling).
    pub warmup: u64,
    /// Write the canary rollback flag when the alarm is raised.
    pub rollback: bool,
    /// Override the rollback flag path (used in tests).
    pub flag_file: Option<&'a Path>,
}

/// What the stable log says a healthy request looks like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Baseline {
    /// Requests with a latency.
    pub requests: u64,
    /// The latency above which a request is slow.
    pub threshold_ms: f64,
    /// The quantile the threshold was read at.
    pub quantile: f64,
    /// Requests that took longer than the threshold.
    pub slow: u64,
    /// Requests whose line also carried a `status`.
    pub with_status: u64,
    /// Of those, the ones that were server errors.
    pub server_errors: u64,
}

/// Why the watch could not start or go on.
#[derive(Debug)]
pub enum WatchError {
    /// A log could not be opened or read.
    Read {
        which: &'static str,
        source: std::io::Error,
    },
    /// The stable log held no latency.
    Empty,
    /// Both logs were given as `-`: standard input can feed only one.
    BothStdin,
    /// An option was outside `(0, 1)`.
    OutOfRange { option: &'static str, value: f64 },
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { which, source } => write!(f, "cannot read the {which} log: {source}"),
            Self::Empty => write!(
                f,
                "the baseline log holds no latency (expected a number, a JSON line \
                 with `duration_ms`, or a `duration_ms: ` / `duration_ms=` pair per line)"
            ),
            Self::BothStdin => write!(
                f,
                "--baseline and --candidate cannot both be `-` (standard input)"
            ),
            Self::OutOfRange { option, value } => {
                write!(
                    f,
                    "{option} must be between 0 and 1 (exclusive), got {value}"
                )
            }
        }
    }
}

impl std::error::Error for WatchError {}

/// The latency and status of each request line of `reader`, in order.
/// Blank, comment and pretty-format continuation lines are skipped; lines
/// with no latency yield `None`.
fn requests(
    reader: impl BufRead,
) -> impl Iterator<Item = std::io::Result<Option<(f64, Option<u16>)>>> {
    reader.lines().filter_map(|line| {
        let line = match line {
            Ok(line) => line,
            Err(e) => return Some(Err(e)),
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || is_pretty_continuation(trimmed) {
            return None;
        }
        Some(Ok(latency_ms(trimmed)
            .filter(|ms| ms.is_finite() && *ms >= 0.0)
            .map(|ms| (ms, status_code(trimmed)))))
    })
}

fn open(path: &Path, which: &'static str) -> Result<std::io::BufReader<std::fs::File>, WatchError> {
    std::fs::File::open(path)
        .map(std::io::BufReader::new)
        .map_err(|source| WatchError::Read { which, source })
}

/// Reads the stable log at `path` once. See [`read_baseline_from`].
///
/// # Errors
///
/// [`WatchError::Read`] when the file cannot be read, [`WatchError::Empty`]
/// when it holds no latency.
pub fn read_baseline(path: &Path, quantile: f64, accuracy: f64) -> Result<Baseline, WatchError> {
    read_baseline_from(open(path, "baseline")?, quantile, accuracy)
}

/// Reads a stable log once, so it can be a pipe (`<(kubectl logs …)`, a
/// fifo, standard input) as well as a file.
///
/// The sketch gives an estimate of the slow quantile. The latencies are
/// kept (8 bytes per request) to settle the threshold on an observed
/// latency and count the requests above it exactly.
///
/// The sketch's estimate can sit just under a value many requests share (a
/// log massed at 20 ms reads about 19.9 ms), and counting against it would
/// call all of them slow. So the threshold is the largest observed latency
/// at or under the estimate's upper error bound, `estimate · (1 + accuracy)`:
/// no observed latency lies between the two, and ties with it are not slow.
///
/// # Errors
///
/// [`WatchError::Read`] when the log cannot be read, [`WatchError::Empty`]
/// when it holds no latency.
pub fn read_baseline_from(
    reader: impl BufRead,
    quantile: f64,
    accuracy: f64,
) -> Result<Baseline, WatchError> {
    let mut sketch = DdSketch::new(accuracy);
    let mut latencies = Vec::new();
    let mut baseline = Baseline {
        requests: 0,
        threshold_ms: 0.0,
        quantile,
        slow: 0,
        with_status: 0,
        server_errors: 0,
    };
    for request in requests(reader) {
        let request = request.map_err(|source| WatchError::Read {
            which: "baseline",
            source,
        })?;
        let Some((ms, status)) = request else {
            continue;
        };
        sketch.observe(ms);
        latencies.push(ms);
        baseline.requests += 1;
        if let Some(status) = status {
            baseline.with_status += 1;
            if errors::is_server_error(status) {
                baseline.server_errors += 1;
            }
        }
    }
    let estimate = sketch.quantile(quantile).ok_or(WatchError::Empty)?;
    let cap = estimate * (1.0 + accuracy);
    for ms in latencies {
        if ms > cap {
            baseline.slow += 1;
        } else {
            baseline.threshold_ms = baseline.threshold_ms.max(ms);
        }
    }
    Ok(baseline)
}

/// An upper bound on a Bernoulli rate from `hits` of `trials`, wrong with
/// probability at most `delta`: the largest `p` with
/// `trials · KL(hits/trials ‖ p) ≤ ln(1/delta)` (the Chernoff bound).
///
/// Unlike a normal approximation it is valid at every size, and it never
/// returns `0`: from zero failures in `n` trials it gives `1 − delta^(1/n)`.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn chernoff_upper(hits: u64, trials: u64, delta: f64) -> f64 {
    if trials == 0 {
        return 1.0;
    }
    let n = trials as f64;
    let rate = hits.min(trials) as f64 / n;
    let budget = (1.0 / delta).ln() / n;
    let (mut low, mut high) = (rate, 1.0);
    for _ in 0..100 {
        let mid = f64::midpoint(low, high);
        if bernoulli_kl(rate, mid) > budget {
            high = mid;
        } else {
            low = mid;
        }
    }
    low
}

/// An upper bound on the chance that a stable request lands above a
/// threshold that was itself read from the stable log, wrong with
/// probability at most `delta`: `slow/requests + sqrt(ln(1/delta) / 2n)`,
/// the one-sided Dvoretzky-Kiefer-Wolfowitz bound (Massart's constant). It
/// holds at every threshold at once, so a threshold picked from the same
/// data keeps it.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn dkw_upper(slow: u64, requests: u64, delta: f64) -> f64 {
    if requests == 0 {
        return 1.0;
    }
    let n = requests as f64;
    let margin = ((1.0 / delta).ln() / (2.0 * n)).sqrt();
    (slow.min(requests) as f64 / n + margin).min(1.0)
}

/// `KL(Bernoulli(p) ‖ Bernoulli(q))` in nats, with `0 · ln 0 = 0`.
fn bernoulli_kl(p: f64, q: f64) -> f64 {
    let term = |a: f64, b: f64| if a <= 0.0 { 0.0 } else { a * (a / b).ln() };
    term(p, q) + term(1.0 - p, 1.0 - q)
}

/// An anytime-valid one-sided test that a stream of coin flips lands heads
/// more often than `reference`.
///
/// It keeps, for each rate of a grid above `reference`, the log likelihood
/// ratio of the flips so far under that rate against `reference`, and mixes
/// them with equal weights. Under any rate at or below `reference` the
/// mixture is a nonnegative supermartingale starting at 1, so the chance it
/// ever reaches `1 / alpha` is at most `alpha` (Ville's inequality), however
/// many flips are watched.
#[derive(Debug, Clone)]
pub struct Sequential {
    reference: f64,
    alpha: f64,
    /// Per alternative: (ln(p/p0), ln((1−p)/(1−p0))).
    steps: Vec<(f64, f64)>,
    /// Per alternative: the log likelihood ratio so far.
    log_ratios: Vec<f64>,
    trials: u64,
    hits: u64,
    rejected: bool,
}

impl Sequential {
    /// A test of "the rate is higher than `reference`" at `alpha`.
    #[must_use]
    pub fn new(reference: f64, alpha: f64) -> Self {
        let reference = reference.clamp(f64::MIN_POSITIVE, 1.0);
        let mut rates: Vec<f64> = RATIOS
            .iter()
            .map(|r| reference * r)
            .filter(|p| *p < 1.0)
            .collect();
        let halfway = f64::midpoint(reference, 1.0);
        if reference < 1.0 && rates.last().is_none_or(|p| *p < halfway) {
            rates.push(halfway);
        }
        let steps: Vec<(f64, f64)> = rates
            .iter()
            .map(|p| ((p / reference).ln(), ((1.0 - p) / (1.0 - reference)).ln()))
            .collect();
        Self {
            reference,
            alpha,
            log_ratios: vec![0.0; steps.len()],
            steps,
            trials: 0,
            hits: 0,
            rejected: false,
        }
    }

    /// Records one flip. Returns `true` on the flip that first raises the
    /// alarm (and every flip after it).
    pub fn observe(&mut self, hit: bool) -> bool {
        self.trials += 1;
        if hit {
            self.hits += 1;
        }
        for (ratio, (up, down)) in self.log_ratios.iter_mut().zip(&self.steps) {
            *ratio += if hit { *up } else { *down };
        }
        if !self.rejected && self.log_evidence() >= self.log_threshold() {
            self.rejected = true;
        }
        self.rejected
    }

    /// The natural log of the mixed likelihood ratio.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn log_evidence(&self) -> f64 {
        let Some(max) = self.log_ratios.iter().copied().reduce(f64::max) else {
            return f64::NEG_INFINITY;
        };
        let sum: f64 = self.log_ratios.iter().map(|r| (r - max).exp()).sum();
        max + sum.ln() - (self.log_ratios.len() as f64).ln()
    }

    /// `ln(1 / alpha)`: the evidence at which the alarm is raised.
    #[must_use]
    pub fn log_threshold(&self) -> f64 {
        (1.0 / self.alpha).ln()
    }

    /// Whether the test can ever raise the alarm: not when the rate under
    /// test is already 1 (a stable log too short to bound it).
    #[must_use]
    pub const fn can_alarm(&self) -> bool {
        !self.steps.is_empty()
    }

    /// The rate under test.
    #[must_use]
    pub const fn reference(&self) -> f64 {
        self.reference
    }

    /// Flips seen.
    #[must_use]
    pub const fn trials(&self) -> u64 {
        self.trials
    }

    /// Heads seen.
    #[must_use]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    /// The significance of the test.
    #[must_use]
    pub const fn alpha(&self) -> f64 {
        self.alpha
    }
}

/// Which test raised the alarm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alarm {
    /// More canary requests are slow than stable allows.
    Slower,
    /// More canary requests fail than stable allows.
    MoreErrors,
}

/// The running state of one watch.
#[derive(Debug, Clone)]
pub struct Watch {
    pub baseline: Baseline,
    pub slow: Sequential,
    /// `None` when stable's log carries no `status`.
    pub errors: Option<Sequential>,
    /// Canary requests read.
    pub requests: u64,
    /// Canary lines that held no latency.
    pub unreadable: u64,
    pub significance: f64,
    /// The first canary requests, read but not tested.
    pub warmup: u64,
}

impl Watch {
    /// A watch against `baseline` at overall `significance`.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn new(baseline: Baseline, significance: f64) -> Self {
        let tests = if baseline.with_status > 0 { 2.0 } else { 1.0 };
        let share = significance / tests / 2.0;
        let slow = Sequential::new(dkw_upper(baseline.slow, baseline.requests, share), share);
        let errors = (baseline.with_status > 0).then(|| {
            Sequential::new(
                chernoff_upper(baseline.server_errors, baseline.with_status, share),
                share,
            )
        });
        Self {
            baseline,
            slow,
            errors,
            requests: 0,
            unreadable: 0,
            significance,
            warmup: 0,
        }
    }

    /// The same watch, leaving the first `warmup` canary requests untested.
    #[must_use]
    pub const fn with_warmup(mut self, warmup: u64) -> Self {
        self.warmup = warmup;
        self
    }

    /// Records one canary request. Returns the alarm it raised, if any.
    pub fn observe(&mut self, latency_ms: f64, status: Option<u16>) -> Option<Alarm> {
        self.requests += 1;
        if self.requests <= self.warmup {
            return None;
        }
        if self.slow.observe(latency_ms > self.baseline.threshold_ms) {
            return Some(Alarm::Slower);
        }
        if let (Some(test), Some(status)) = (self.errors.as_mut(), status)
            && test.observe(errors::is_server_error(status))
        {
            return Some(Alarm::MoreErrors);
        }
        None
    }

    /// Reads canary lines from `reader` until an alarm, the end of the
    /// stream, or `max_requests`.
    ///
    /// # Errors
    ///
    /// The reader's I/O error.
    pub fn follow(
        &mut self,
        reader: impl BufRead,
        max_requests: Option<u64>,
    ) -> std::io::Result<Option<Alarm>> {
        if max_requests == Some(0) {
            return Ok(None);
        }
        for request in requests(reader) {
            let Some((ms, status)) = request? else {
                self.unreadable += 1;
                continue;
            };
            if let Some(alarm) = self.observe(ms, status) {
                return Ok(Some(alarm));
            }
            if max_requests.is_some_and(|max| self.requests >= max) {
                break;
            }
        }
        Ok(None)
    }

    /// The report for the watch's end, `alarm` being how it ended.
    #[must_use]
    pub fn render(&self, alarm: Option<Alarm>) -> String {
        let mut out = String::from("\u{1F342} Canary watch\n");
        let b = &self.baseline;
        let _ = write!(
            out,
            "   stable   {} requests, p{} {}",
            b.requests,
            fmt_quantile(b.quantile),
            fmt_ms(b.threshold_ms)
        );
        if b.with_status > 0 {
            let _ = write!(out, ", 5xx {}/{}", b.server_errors, b.with_status);
        }
        let _ = writeln!(out);
        let _ = write!(out, "   canary   {} requests read", self.requests);
        if self.warmup > 0 {
            let _ = write!(out, ", the first {} not tested (warm-up)", self.warmup);
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "{}", Self::line("slow", &self.slow));
        match &self.errors {
            Some(test) => {
                let _ = writeln!(out, "{}", Self::line("5xx", test));
            }
            None => {
                let _ = writeln!(
                    out,
                    "   5xx      not tested (the baseline log has no `status`)"
                );
            }
        }
        let tests = if self.errors.is_some() { 2 } else { 1 };
        let _ = writeln!(
            out,
            "   (alarm at evidence {:.0}, chance of a false alarm at most {} over the whole stream, {} test(s))",
            1.0 / self.slow.alpha(),
            self.significance,
            tests
        );
        if self.unreadable > 0 {
            let _ = writeln!(
                out,
                "   ({} canary line(s) held no latency)",
                self.unreadable
            );
        }
        let _ = writeln!(out);
        match alarm {
            Some(Alarm::Slower) => {
                let _ = writeln!(
                    out,
                    "   \u{274C} SLOWER after {} canary requests: {} took longer than stable's p{} {}, \
                     stable allows {}. Roll back.",
                    self.requests,
                    fmt_share(self.slow.hits(), self.slow.trials()),
                    fmt_quantile(b.quantile),
                    fmt_ms(b.threshold_ms),
                    fmt_pct(self.slow.reference())
                );
            }
            Some(Alarm::MoreErrors) => {
                let test = self.errors.as_ref().unwrap_or(&self.slow);
                let _ = writeln!(
                    out,
                    "   \u{274C} MORE ERRORS after {} canary requests: {} answered 5xx, \
                     stable allows {}. Roll back.",
                    self.requests,
                    fmt_share(test.hits(), test.trials()),
                    fmt_pct(test.reference())
                );
            }
            None => {
                let _ = writeln!(
                    out,
                    "   \u{2705} NO ALARM after {} canary requests: the canary has not been shown \
                     slower or failing more (that is not proof it is as good).",
                    self.requests
                );
            }
        }
        out
    }

    fn line(name: &str, test: &Sequential) -> String {
        let mut line = format!(
            "   {name:<8} canary {}  stable allows {}  evidence {}",
            fmt_share(test.hits(), test.trials()),
            fmt_pct(test.reference()),
            fmt_evidence(test.log_evidence())
        );
        if !test.can_alarm() {
            line.push_str("  (cannot raise the alarm: the baseline log is too short)");
        }
        line
    }

    /// The reason written into the rollback flag.
    #[must_use]
    pub fn rollback_reason(&self, alarm: Alarm) -> String {
        let (what, test) = match alarm {
            Alarm::Slower => ("slow", &self.slow),
            Alarm::MoreErrors => ("5xx", self.errors.as_ref().unwrap_or(&self.slow)),
        };
        format!(
            "autumn canary watch: {what} {} vs stable at most {} after {} requests (anytime-valid, significance {})",
            fmt_share(test.hits(), test.trials()),
            fmt_pct(test.reference()),
            self.requests,
            self.significance
        )
    }
}

#[allow(clippy::cast_precision_loss)]
fn fmt_share(hits: u64, trials: u64) -> String {
    let rate = if trials == 0 {
        0.0
    } else {
        hits as f64 / trials as f64
    };
    format!("{hits}/{trials} ({})", fmt_pct(rate))
}

fn fmt_pct(rate: f64) -> String {
    format!("{:.2}%", rate * 100.0)
}

fn fmt_ms(ms: f64) -> String {
    format!("{ms:.1}ms")
}

fn fmt_quantile(q: f64) -> String {
    let pct = q * 100.0;
    if (pct - pct.round()).abs() < 1e-9 {
        format!("{pct:.0}")
    } else {
        format!("{pct}")
    }
}

fn fmt_evidence(log_evidence: f64) -> String {
    if log_evidence < 0.0 {
        format!("{:.2}", log_evidence.exp())
    } else if log_evidence.exp() < 1e9 {
        format!("{:.1}", log_evidence.exp())
    } else {
        format!("1e{:.0}", log_evidence / std::f64::consts::LN_10)
    }
}

/// Runs `autumn canary watch`. Returns the process exit code.
#[must_use]
pub fn run(opts: &WatchOptions<'_>) -> i32 {
    match watch(opts) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("\u{274C} {e}");
            1
        }
    }
}

fn watch(opts: &WatchOptions<'_>) -> Result<i32, WatchError> {
    for (option, value) in [
        ("--significance", opts.significance),
        ("--slow-quantile", opts.slow_quantile),
        ("--accuracy", opts.accuracy),
    ] {
        if !(value > 0.0 && value < 1.0) {
            return Err(WatchError::OutOfRange { option, value });
        }
    }
    let stdin = Path::new("-");
    if opts.baseline == stdin && opts.candidate == stdin {
        return Err(WatchError::BothStdin);
    }
    let baseline = if opts.baseline == stdin {
        read_baseline_from(std::io::stdin().lock(), opts.slow_quantile, opts.accuracy)?
    } else {
        read_baseline(opts.baseline, opts.slow_quantile, opts.accuracy)?
    };
    let mut watch = Watch::new(baseline, opts.significance).with_warmup(opts.warmup);
    let read = |source| WatchError::Read {
        which: "candidate",
        source,
    };
    let alarm = if opts.candidate == Path::new("-") {
        watch.follow(std::io::stdin().lock(), opts.max_requests)
    } else {
        watch.follow(open(opts.candidate, "candidate")?, opts.max_requests)
    }
    .map_err(read)?;
    eprint!("{}", watch.render(alarm));
    let Some(alarm) = alarm else {
        return Ok(0);
    };
    if opts.rollback {
        eprintln!();
        let reason = watch.rollback_reason(alarm);
        crate::canary::run_rollback(&crate::canary::RollbackOptions {
            reason: Some(&reason),
            requested_by: Some("autumn canary watch"),
            flag_file: opts.flag_file,
        });
    }
    Ok(EXIT_SLOWER)
}

#[cfg(test)]
mod tests;
