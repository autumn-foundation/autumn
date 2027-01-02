//! `autumn jobs forecast`: when the workers catch up with the job queues, and
//! how many workers it takes to do it in time.
//!
//! The command reads the `autumn_jobs` table once: the jobs that wait, the
//! jobs that run, and from the history how long a run of each job takes and
//! how many new ones come. Then it plays the queues forward. Each step asks
//! [`ForecastWorkers`], so the queue order, the pins, the caps and the
//! reserved slots are those of the job runtime. A job's own concurrency limit
//! holds too.
//!
//! A queue has caught up when no ready job waits for a worker.
//!
//! What the forecast assumes:
//!
//! - A run takes the mean time of its job's finished runs, times the mean
//!   number of attempts.
//! - New jobs come evenly, at the rate of the history without its busiest
//!   twelfth. So a burst, often the reason to ask, does not count as the
//!   usual rate.
//!
//! Exit codes: `0` every queue catches up within `--within`, `3` one does not,
//! `2` the database could not be reached, `1` any other failure, also when there
//! are too many jobs to play as far as `--within`.

mod read;
mod sim;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::time::Duration;

use autumn_web::config::JobConfig;
use autumn_web::job::forecast::ForecastWorkers;

use self::sim::{Outcome, Plan};
use crate::exit::Exit;
use crate::pg;

/// The command's name in error messages.
const COMMAND: &str = "jobs forecast";

/// The exit code when a queue does not catch up in time. `2` already means
/// that the database could not be reached.
pub const EXIT_LATE: i32 = 3;

const SECOND: i64 = 1_000_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// The most jobs read, and the most the forecast starts.
const MAX_JOBS: usize = 2_000_000;

/// The most workers per process the search for a sufficient number tries.
const MAX_WORKERS: usize = 1024;

/// Options of `autumn jobs forecast`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForecastOptions {
    /// Workers per process, in place of `jobs.workers`.
    pub workers: Option<usize>,
    /// How many processes run workers.
    pub replicas: Option<usize>,
    /// The time each queue has to catch up.
    pub within: Duration,
    /// How far back run times and new jobs are measured.
    pub history: Duration,
    /// `(job, run time)` pairs that replace the measured time.
    pub run_times: Vec<(String, Duration)>,
}

/// Why `--within` or `--history` was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("expected a length from 1m to 7d, for example 30m or 6h")]
pub struct InvalidLength;

/// Parses `--within` and `--history`.
///
/// # Errors
///
/// [`InvalidLength`] for anything but a duration of 1 minute to 7 days.
pub fn parse_length(text: &str) -> Result<Duration, InvalidLength> {
    autumn_web::task::parse_duration(text)
        .filter(|length| (60..=7 * 24 * 3600).contains(&length.as_secs()))
        .ok_or(InvalidLength)
}

/// Why `--run-time` was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("expected <job>=<duration>, for example send_receipt=2s")]
pub struct InvalidRunTime;

/// Parses `--run-time send_receipt=2s`, or `=500ms`.
///
/// # Errors
///
/// [`InvalidRunTime`] without a job name or with a duration that is zero or
/// does not parse.
pub fn parse_run_time(text: &str) -> Result<(String, Duration), InvalidRunTime> {
    let (name, length) = text.split_once('=').ok_or(InvalidRunTime)?;
    let length = length
        .strip_suffix("ms")
        .map_or_else(
            || autumn_web::task::parse_duration(length),
            |millis| millis.parse().ok().map(Duration::from_millis),
        )
        .filter(|length| !length.is_zero())
        .ok_or(InvalidRunTime)?;
    if name.trim().is_empty() {
        return Err(InvalidRunTime);
    }
    Ok((name.trim().to_owned(), length))
}

/// Jobs that share a queue, a name and a concurrency limit. They start in the
/// order they became ready.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Lane {
    pub queue: String,
    pub name: String,
    /// The scope of `limit`. `None` when one limit covers every job `name`.
    pub key: Option<String>,
    pub limit: Option<usize>,
}

/// The new jobs of one lane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Arrivals {
    pub lane: usize,
    /// How many come in the length of the history.
    pub count: f64,
    /// The mean time from the enqueue until the job was due: 0 for a job
    /// enqueued to run at once.
    pub delay: i64,
}

/// The finished runs of one job.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct History {
    pub runs: i64,
    /// Worker time one job takes, retries included.
    pub micros: f64,
}

/// What the job table holds. Times are microseconds from now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub lanes: Vec<Lane>,
    /// `(lane, due)`, the time at most 0 for a job that waits now.
    pub queued: Vec<(usize, i64)>,
    /// `(lane, time since it started)`.
    pub running: Vec<(usize, i64)>,
    pub arrivals: Vec<Arrivals>,
    pub history: HashMap<String, History>,
}

fn micros(length: Duration) -> i64 {
    i64::try_from(length.as_micros()).unwrap_or(i64::MAX)
}

/// The worker time of a job of each lane, and the jobs for which the history
/// has none. Those take the mean of all runs. A job in a queue of `uncovered`
/// is not in the report, so its time may be unknown.
///
/// # Errors
///
/// The sentence to print when no job has a time.
fn run_times(
    snapshot: &Snapshot,
    given: &[(String, Duration)],
    uncovered: &BTreeSet<String>,
) -> Result<(Vec<i64>, BTreeSet<String>, i64), NoHistory> {
    #[allow(clippy::cast_precision_loss, reason = "a count of runs")]
    let (total, runs) = snapshot
        .history
        .values()
        .fold((0.0, 0.0), |(total, runs), job| {
            let weight = job.runs as f64;
            (job.micros.mul_add(weight, total), runs + weight)
        });
    let mean = if runs > 0.0 { total / runs } else { 0.0 };
    let mut guessed = BTreeSet::new();
    let times = snapshot
        .lanes
        .iter()
        .map(|lane| {
            let given = given.iter().rev().find(|(name, _)| *name == lane.name);
            if let Some((_, length)) = given {
                return micros(*length);
            }
            let measured = snapshot.history.get(&lane.name).map(|job| job.micros);
            if measured.is_none() && !uncovered.contains(&lane.queue) {
                guessed.insert(lane.name.clone());
            }
            round(measured.unwrap_or(mean)).max(1)
        })
        .collect();
    if runs == 0.0 && !guessed.is_empty() {
        return Err(NoHistory(guessed));
    }
    Ok((times, guessed, round(mean)))
}

/// How many parts the history is cut into, to find its busiest one.
const SLICES: i64 = 12;

/// Jobs of one lane that came in one slice of the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Came {
    pub lane: usize,
    /// Whether they were enqueued to run later.
    pub delayed: bool,
    pub slice: i64,
    pub count: i64,
    /// The sum of their delays.
    pub delay: i64,
}

/// The rate of new jobs without the busiest slice.
///
/// The busiest slice is that of a job's name: a name can have one lane per
/// concurrency key, and one lane holds too few jobs to tell.
#[allow(clippy::cast_precision_loss, reason = "counts of jobs, and rates")]
fn steady(lanes: &[Lane], came: &[Came]) -> Vec<Arrivals> {
    let name = |one: &Came| {
        let lane = &lanes[one.lane];
        (lane.queue.as_str(), lane.name.as_str(), one.delayed)
    };
    let mut slices: BTreeMap<_, BTreeMap<i64, i64>> = BTreeMap::new();
    for one in came {
        *slices
            .entry(name(one))
            .or_default()
            .entry(one.slice)
            .or_default() += one.count;
    }
    let busiest: BTreeMap<_, i64> = slices
        .into_iter()
        .filter_map(|(name, slices)| {
            let (slice, _) = slices.into_iter().max_by_key(|(_, count)| *count)?;
            Some((name, slice))
        })
        .collect();
    let mut counts: BTreeMap<(usize, bool), (i64, i64)> = BTreeMap::new();
    for one in came {
        let (count, delay) = counts.entry((one.lane, one.delayed)).or_default();
        if busiest[&name(one)] != one.slice {
            *count += one.count;
            *delay = delay.saturating_add(one.delay);
        }
    }
    let whole = SLICES as f64 / (SLICES - 1) as f64;
    counts
        .into_iter()
        .map(|((lane, _), (count, delay))| Arrivals {
            lane,
            count: count as f64 * whole,
            delay: delay / count.max(1),
        })
        .collect()
}

/// No job in the history has finished, so there is no run time to go by.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "no job has finished in the history, so how long a run takes is unknown.\n  Give a longer \
     --history, or the time of each job: {}",
    .0.iter().map(|name| format!("--run-time {name}=2s")).collect::<Vec<_>>().join(" ")
)]
pub struct NoHistory(BTreeSet<String>);

#[allow(
    clippy::cast_possible_truncation,
    reason = "`as` saturates, and a run time is far from the limit"
)]
const fn round(micros: f64) -> i64 {
    micros.round() as i64
}

/// One queue in the report.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    queue: String,
    waiting: usize,
    /// The time the oldest ready job has waited.
    oldest: i64,
    running: usize,
    per_minute: f64,
    /// When it has caught up, with new jobs and without. `None` when it has
    /// not by the end of the forecast.
    caught_up: Option<i64>,
    alone: Option<i64>,
}

/// The workers per process with which every queue catches up in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Enough {
    Workers(usize),
    /// Not even [`MAX_WORKERS`].
    Never,
}

/// The whole answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Forecast {
    rows: Vec<Row>,
    /// Queues with jobs that `jobs.pin` keeps these workers away from.
    uncovered: Vec<String>,
    replicas: usize,
    /// Whether `replicas` comes from the running jobs, not from the user.
    inferred: bool,
    workers: usize,
    /// More jobs run than these workers can hold.
    overfull: Option<usize>,
    /// New work as a share of the worker time.
    load: f64,
    guessed: BTreeSet<String>,
    mean: i64,
    within: i64,
    history: i64,
    /// The times the two forecasts reached.
    reached: i64,
    reached_alone: i64,
    /// Whether the forecast stopped before `within`, at its limit of jobs.
    cut_short: bool,
    /// For workers that are late. `None` also when there are too many jobs to tell.
    enough: Option<Enough>,
}

impl Forecast {
    /// The queues that do not catch up in time.
    fn late(&self) -> Vec<&str> {
        if self.cut_short {
            return Vec::new();
        }
        self.not_in_time()
    }

    /// The queues that had not caught up when the forecast was cut short.
    fn undecided(&self) -> Vec<&str> {
        if self.cut_short {
            self.not_in_time()
        } else {
            Vec::new()
        }
    }

    fn not_in_time(&self) -> Vec<&str> {
        self.rows
            .iter()
            .filter(|row| row.caught_up.is_none_or(|at| at > self.within))
            .map(|row| row.queue.as_str())
            .collect()
    }
}

/// Plays `snapshot` forward on the workers of `config`.
///
/// # Errors
///
/// [`NoHistory`] when no run time is known.
pub fn forecast(
    snapshot: &Snapshot,
    config: &JobConfig,
    opts: &ForecastOptions,
) -> Result<Forecast, NoHistory> {
    forecast_up_to(MAX_JOBS, snapshot, config, opts)
}

/// [`forecast`], which stops when `max_starts` jobs have started.
fn forecast_up_to(
    max_starts: usize,
    snapshot: &Snapshot,
    config: &JobConfig,
    opts: &ForecastOptions,
) -> Result<Forecast, NoHistory> {
    let mut config = config.clone();
    config.workers = opts.workers.unwrap_or(config.workers).max(1);
    let queues: BTreeSet<&String> = snapshot.lanes.iter().map(|lane| &lane.queue).collect();
    let queues: Vec<String> = queues.into_iter().cloned().collect();
    let uncovered: BTreeSet<String> = ForecastWorkers::new(&config, &queues)
        .uncovered()
        .iter()
        .filter(|queue| queues.contains(queue))
        .cloned()
        .collect();
    let covered = |lane: usize| !uncovered.contains(&snapshot.lanes[lane].queue);

    let (times, guessed, mean) = run_times(snapshot, &opts.run_times, &uncovered)?;
    let history = micros(opts.history);
    let within = micros(opts.within);
    let busy = snapshot.running.iter().filter(|(l, _)| covered(*l)).count();
    let replicas = opts
        .replicas
        .unwrap_or_else(|| busy.div_ceil(config.workers))
        .max(1);
    let plan = Plan {
        snapshot,
        queues: &queues,
        skipped: &uncovered,
        times: &times,
        history,
        replicas,
        max_starts,
    };
    let horizon = within.max(DAY);
    let with_new = plan.play(&config, true, horizon);
    let alone = plan.play(&config, false, horizon);

    let mut rows = rows(snapshot, &queues, &with_new, &alone, history);
    rows.retain(|row| !uncovered.contains(&row.queue));
    let slots = replicas.saturating_mul(config.workers);
    #[allow(clippy::cast_precision_loss, reason = "a display ratio")]
    let load = snapshot
        .arrivals
        .iter()
        .filter(|a| covered(a.lane))
        .map(|a| a.count * times[a.lane] as f64)
        .sum::<f64>()
        / (history as f64 * slots as f64);
    let mut answer = Forecast {
        rows,
        uncovered: uncovered.iter().cloned().collect(),
        replicas,
        inferred: opts.replicas.is_none(),
        workers: config.workers,
        overfull: (busy > slots).then_some(busy),
        load,
        guessed,
        mean,
        within,
        history,
        reached: with_new.reached,
        reached_alone: alone.reached,
        cut_short: with_new.all_by(within).is_none(),
        enough: None,
    };
    if !answer.late().is_empty() {
        answer.enough = enough_workers(&plan, &config, within);
    }
    Ok(answer)
}

/// The fewest workers per process with which every queue catches up in time.
/// `None` when one of the runs it takes to find out is cut short.
fn enough_workers(plan: &Plan<'_>, config: &JobConfig, within: i64) -> Option<Enough> {
    let in_time = |workers: usize| {
        let config = JobConfig {
            workers,
            ..config.clone()
        };
        plan.play(&config, true, within).all_by(within)
    };
    let mut low = config.workers;
    let mut high = low;
    loop {
        high = high.saturating_mul(2).min(MAX_WORKERS);
        if high <= low {
            return Some(Enough::Never);
        }
        if in_time(high)? {
            break;
        }
        low = high;
    }
    while high - low > 1 {
        let middle = low.midpoint(high);
        if in_time(middle)? {
            high = middle;
        } else {
            low = middle;
        }
    }
    Some(Enough::Workers(high))
}

fn rows(
    snapshot: &Snapshot,
    queues: &[String],
    with_new: &Outcome,
    alone: &Outcome,
    history: i64,
) -> Vec<Row> {
    let mut rows: BTreeMap<&str, Row> = queues
        .iter()
        .enumerate()
        .map(|(at, queue)| {
            let row = Row {
                queue: queue.clone(),
                waiting: 0,
                oldest: 0,
                running: 0,
                per_minute: 0.0,
                caught_up: with_new.caught_up[at],
                alone: alone.caught_up[at],
            };
            (queue.as_str(), row)
        })
        .collect();
    let mut with = |lane: usize, change: &mut dyn FnMut(&mut Row)| {
        if let Some(row) = rows.get_mut(snapshot.lanes[lane].queue.as_str()) {
            change(row);
        }
    };
    for &(lane, due) in snapshot.queued.iter().filter(|(_, due)| *due <= 0) {
        with(lane, &mut |row| {
            row.waiting += 1;
            row.oldest = row.oldest.max(-due);
        });
    }
    for &(lane, _) in &snapshot.running {
        with(lane, &mut |row| row.running += 1);
    }
    for arrivals in &snapshot.arrivals {
        #[allow(clippy::cast_precision_loss, reason = "a display rate")]
        let per_minute = arrivals.count * MINUTE as f64 / history as f64;
        with(arrivals.lane, &mut |row| row.per_minute += per_minute);
    }
    rows.into_values().collect()
}

/// `2d5h`, `1h30m`, `12m30s`, `45s`, `1.2s` or `850ms`.
fn length(micros: i64) -> String {
    #[allow(clippy::cast_precision_loss, reason = "under ten seconds")]
    if micros < 10 * SECOND {
        let seconds = micros as f64 / SECOND as f64;
        return if micros < SECOND {
            format!("{}ms", (micros + 999) / 1000)
        } else {
            format!("{seconds:.1}s")
        };
    }
    let parts = [
        (micros / DAY, "d"),
        (micros % DAY / HOUR, "h"),
        (micros % HOUR / MINUTE, "m"),
        (micros % MINUTE / SECOND, "s"),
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

/// `in 42m (38m with no new jobs)`, `now` or `not within 1d`.
fn when(row: &Row, answer: &Forecast) -> String {
    let at = |at: Option<i64>, reached: i64| {
        at.map_or_else(
            || format!("not within {}", length(reached)),
            |at| match at {
                0 => "now".to_owned(),
                at => format!("in {}", length(at)),
            },
        )
    };
    let with_new = at(row.caught_up, answer.reached);
    let alone = at(row.alone, answer.reached_alone);
    if with_new == alone {
        with_new
    } else {
        format!("{with_new} ({alone} with no new jobs)")
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The human report.
#[must_use]
pub fn render(answer: &Forecast) -> String {
    let mut out = String::from("\u{1F342} Jobs forecast\n\n");
    let _ = writeln!(
        out,
        "   {} with {} each{}.",
        plural(answer.replicas, "process", "processes"),
        plural(answer.workers, "worker", "workers"),
        if answer.inferred {
            ", judged by the jobs that run now (set it with --replicas)"
        } else {
            ""
        }
    );
    let _ = writeln!(
        out,
        "   Run times and new jobs are those of the last {}.\n",
        length(answer.history)
    );
    if answer.rows.is_empty() {
        out.push_str("   \u{2705} No job waits, runs or came in that time.\n");
    } else {
        render_rows(&mut out, answer);
    }
    render_notes(&mut out, answer);
    out
}

fn render_rows(out: &mut String, answer: &Forecast) {
    let width = answer.rows.iter().map(|row| row.queue.chars().count());
    let width = width.max().unwrap_or(0).max("Queue".len());
    let _ = writeln!(
        out,
        "   {:width$}  {:>9}  {:>7}  {:>7}  {:>8}  Caught up",
        "Queue", "Waiting", "Oldest", "Running", "New/min"
    );
    for row in &answer.rows {
        let oldest = if row.waiting == 0 {
            "-".to_owned()
        } else {
            length(row.oldest)
        };
        let _ = writeln!(
            out,
            "   {:width$}  {:>9}  {oldest:>7}  {:>7}  {:>8.1}  {}",
            row.queue,
            row.waiting,
            row.running,
            row.per_minute,
            when(row, answer)
        );
    }
    let _ = writeln!(
        out,
        "\n   New jobs fill {:.0}% of the worker time.",
        answer.load * 100.0
    );
}

fn render_notes(out: &mut String, answer: &Forecast) {
    if let Some(busy) = answer.overfull {
        let _ = writeln!(
            out,
            "   \u{26A0}\u{FE0F}  {busy} jobs run now, more than these workers can hold. Is \
             --replicas or --workers too low?"
        );
    }
    for name in &answer.guessed {
        let _ = writeln!(
            out,
            "   \u{26A0}\u{FE0F}  `{name}` has not finished in that time. Counted as {}, the \
             mean of all jobs. Set it with --run-time {name}=2s",
            length(answer.mean)
        );
    }
    if !answer.uncovered.is_empty() {
        let _ = writeln!(
            out,
            "   \u{2139}\u{FE0F}  jobs.pin keeps these workers away from: {}",
            answer.uncovered.join(", ")
        );
    }
    let undecided = answer.undecided();
    if !undecided.is_empty() {
        let _ = writeln!(
            out,
            "   \u{26A0}\u{FE0F}  Too many jobs to say whether these catch up within {}: {}.\n      \
             The forecast reached {}. Give a shorter --within.",
            length(answer.within),
            undecided.join(", "),
            length(answer.reached)
        );
        return;
    }
    let late = answer.late();
    if late.is_empty() {
        if !answer.rows.is_empty() {
            let _ = writeln!(
                out,
                "   \u{2705} Every queue catches up within {}.",
                length(answer.within)
            );
        }
        return;
    }
    let _ = writeln!(
        out,
        "   \u{274C} Not caught up within {}: {}.",
        length(answer.within),
        late.join(", ")
    );
    match answer.enough {
        Some(Enough::Workers(workers)) => {
            let _ = writeln!(
                out,
                "      {workers} workers in each process would be enough (now {}).",
                answer.workers
            );
        }
        None => {
            out.push_str("      Too many jobs to say how many workers would be enough.\n");
        }
        Some(Enough::Never) => {
            let _ = writeln!(
                out,
                "      More workers do not help: {MAX_WORKERS} in each process are not enough \
                 either.\n      Look at `concurrency` in [jobs.queues] and in #[job]."
            );
        }
    }
}

/// Run `autumn jobs forecast`.
///
/// # Errors
///
/// An [`Exit`] when the configuration or the table cannot be read, when no run
/// time is known, when a queue does not catch up in time, or when there are too
/// many jobs to tell.
pub fn run(opts: &ForecastOptions) -> Result<(), Exit> {
    let Some(config) = crate::slo::check::load_config() else {
        return Err(Exit::silent(1));
    };
    let jobs = &config.jobs;
    if jobs.backend != "postgres" {
        return Err(pg::failure(
            COMMAND,
            format!(
                "the forecast reads the Postgres job table, and jobs.backend is \"{}\"",
                jobs.backend
            ),
        ));
    }
    let snapshot = read::snapshot(opts.history, jobs.postgres.visibility_timeout_ms)?;
    let answer = forecast(&snapshot, jobs, opts).map_err(|e| pg::failure(COMMAND, e))?;
    print!("{}", render(&answer));
    if jobs.postgres.shard_local {
        println!(
            "   \u{2139}\u{FE0F}  jobs.postgres.shard_local is on: jobs on the shards are not counted."
        );
    }
    if !answer.late().is_empty() {
        Err(Exit::silent(EXIT_LATE))
    } else if !answer.undecided().is_empty() {
        Err(Exit::silent(1))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
