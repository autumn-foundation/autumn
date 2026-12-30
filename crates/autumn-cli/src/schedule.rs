//! `autumn schedule forecast` — when each `#[scheduled]` task runs next, and
//! which ones never will.
//!
//! The scheduler finds a bad cron expression or time zone name when the app
//! starts: it logs one line, and the task never runs, or runs in UTC. The
//! forecast reads the declared tasks from the architecture graph and works
//! out their run times with the scheduler's own rules
//! (`autumn_web::time::forecast`), before the app is deployed.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use autumn_web::graph::NodeKind;
use autumn_web::graph::manifest::ArchitectureGraph;
use autumn_web::time::forecast::{CronForecast, CronForecastError};
use autumn_web::time::tz::{Offset, TimeZone};
use autumn_web::time::{SignedDuration, Timestamp};

use crate::exit::Exit;
use crate::graph::{self, BuildTarget};

/// The longest window, in days.
pub const MAX_DAYS: u16 = 31;
/// Runs counted per task: one a minute for a month fits.
const MAX_RUNS: usize = 50_000;
/// How far ahead the clock changes are read.
const CLOCK_CHANGE_DAYS: i64 = 366;
/// Seconds in a row before a task counts as one that is meant to run every
/// second.
const MAX_BURST: usize = 3_600;
/// Groups of tasks that start together, in the report.
const MAX_TOGETHER: usize = 3;

/// Options for `autumn schedule forecast`.
pub struct ForecastOptions<'a> {
    /// Read this graph and do not build the app.
    pub graph: Option<&'a str>,
    /// How to build the app.
    pub build: BuildTarget<'a>,
    /// The start of the window, now if `None`.
    pub from: Option<Timestamp>,
    /// The length of the window.
    pub days: u16,
}

/// Run `autumn schedule forecast`.
///
/// # Errors
///
/// Exit 1 when the graph cannot be read, 2 when a task never runs or its time
/// zone is unknown.
pub fn run(opts: &ForecastOptions<'_>) -> Result<(), Exit> {
    let graph = opts
        .graph
        .map_or_else(|| graph::dump(&opts.build), graph::read_committed)
        .map_err(Exit::from)?;
    let from = opts.from.unwrap_or_else(Timestamp::now);
    let forecast = Forecast::new(&declared_tasks(&graph), from, opts.days);
    print!("{}", forecast.render());
    if forecast.has_broken_task() {
        return Err(Exit::silent(2));
    }
    Ok(())
}

/// A `#[scheduled]` task, as the graph writes it down.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Task {
    name: String,
    schedule: Schedule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Schedule {
    /// `every = "15m"`.
    Every(String),
    /// `cron = "..."`, with its `tz`.
    Cron {
        expression: String,
        zone: Option<String>,
    },
}

impl Schedule {
    /// Read the graph's text: a duration, `<cron>` or `<cron> (<tz>)`.
    fn parse(text: &str) -> Self {
        if autumn_web::task::parse_duration(text).is_some() {
            return Self::Every(text.to_owned());
        }
        let (expression, zone) = text
            .strip_suffix(')')
            .and_then(|rest| rest.rsplit_once(" ("))
            .map_or((text, None), |(cron, zone)| (cron, Some(zone.to_owned())));
        Self::Cron {
            expression: expression.to_owned(),
            zone,
        }
    }
}

fn declared_tasks(graph: &ArchitectureGraph) -> Vec<Task> {
    graph
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::ScheduledTask)
        .map(|node| {
            // The graph leaves out an empty schedule. `cron = ""` is one, and
            // the scheduler refuses it.
            let text = node.job.as_ref().and_then(|job| job.schedule.as_deref());
            Task {
                name: node.name.clone(),
                schedule: Schedule::parse(text.unwrap_or_default()),
            }
        })
        .collect()
}

/// What the scheduler does with one task.
#[derive(Debug)]
enum Outlook {
    /// Runs on a timer that starts with the app.
    Timer(String),
    /// Never runs, and why.
    Never { schedule: String, reason: String },
    /// Runs on the clock.
    Clock(ClockOutlook),
}

#[derive(Debug)]
struct ClockOutlook {
    schedule: String,
    /// The zone name the scheduler does not know, so it uses UTC.
    unknown_zone: Option<String>,
    next: String,
    /// Runs in the window, up to [`MAX_RUNS`] + 1.
    runs: usize,
    /// Runs one second apart, when the task then stops.
    burst: Option<usize>,
}

/// One change of the clock in one zone, and the tasks it touches.
#[derive(Debug, PartialEq, Eq)]
struct ClockChange {
    zone: String,
    date: String,
    /// The wall clock times that do not happen, or happen twice.
    range: String,
    forward: bool,
    effects: Vec<String>,
}

/// Tasks that start in the same second.
#[derive(Debug, PartialEq, Eq)]
struct Together {
    names: Vec<String>,
    times: usize,
    first: Timestamp,
}

#[derive(Debug)]
struct Forecast {
    from: Timestamp,
    to: Timestamp,
    tasks: Vec<(String, Outlook)>,
    clock_changes: Vec<ClockChange>,
    together: Vec<Together>,
}

impl Forecast {
    fn new(tasks: &[Task], from: Timestamp, days: u16) -> Self {
        let to = later(from, i64::from(days));
        let mut outlooks = Vec::new();
        let mut starts: BTreeMap<Timestamp, Vec<usize>> = BTreeMap::new();
        let mut changes: BTreeMap<(Timestamp, String), ClockChange> = BTreeMap::new();
        for (index, task) in tasks.iter().enumerate() {
            let outlook = match &task.schedule {
                Schedule::Every(every) => Outlook::Timer(every.clone()),
                Schedule::Cron { expression, zone } => match resolve(expression, zone.as_deref()) {
                    Err(reason) => Outlook::Never {
                        schedule: expression.clone(),
                        reason,
                    },
                    Ok((cron, unknown_zone)) => {
                        let runs = runs_between(&cron, from, to, MAX_RUNS + 1);
                        if runs.len() <= MAX_RUNS {
                            for run in &runs {
                                starts.entry(*run).or_default().push(index);
                            }
                        }
                        if let (Some(zone), None) = (zone, &unknown_zone) {
                            add_clock_changes(
                                &mut changes,
                                &task.name,
                                (expression, zone),
                                &cron,
                                from,
                            );
                        }
                        clock_outlook(task, &cron, unknown_zone, from, runs.len())
                    }
                },
            };
            outlooks.push((task.name.clone(), outlook));
        }
        Self {
            from,
            to,
            tasks: outlooks,
            clock_changes: changes.into_values().collect(),
            together: starts_together(tasks, starts),
        }
    }

    /// Whether a task never runs, or runs in a zone nobody asked for.
    fn has_broken_task(&self) -> bool {
        self.tasks.iter().any(|(_, outlook)| match outlook {
            Outlook::Timer(_) => false,
            Outlook::Never { .. } => true,
            Outlook::Clock(clock) => clock.unknown_zone.is_some(),
        })
    }

    fn render(&self) -> String {
        if self.tasks.is_empty() {
            return "This app declares no #[scheduled] task.\n".to_owned();
        }
        let mut out = format!(
            "{}, {} to {}\n\n",
            count(self.tasks.len(), "scheduled task"),
            wall_clock(self.from, &TimeZone::UTC),
            wall_clock(self.to, &TimeZone::UTC),
        );
        self.render_table(&mut out);
        self.render_problems(&mut out);
        self.render_clock_changes(&mut out);
        self.render_together(&mut out);
        out
    }

    fn render_table(&self, out: &mut String) {
        let rows: Vec<[String; 4]> = std::iter::once(["Task", "Schedule", "Next run", "Runs"])
            .map(|header| header.map(str::to_owned))
            .chain(self.tasks.iter().map(|(name, outlook)| {
                let [schedule, next, runs] = match outlook {
                    Outlook::Timer(every) => [
                        format!("every {every}"),
                        "timer starts with the app".to_owned(),
                        "-".to_owned(),
                    ],
                    Outlook::Never { schedule, .. } => {
                        [schedule.clone(), "never".to_owned(), "0".to_owned()]
                    }
                    Outlook::Clock(clock) => [
                        clock.schedule.clone(),
                        clock.next.clone(),
                        if clock.runs > MAX_RUNS {
                            format!("over {MAX_RUNS}")
                        } else {
                            clock.runs.to_string()
                        },
                    ],
                };
                [name.clone(), schedule, next, runs]
            }))
            .collect();
        let width = |column: usize| rows.iter().map(|row| row[column].chars().count()).max();
        let widths = [0, 1, 2].map(|column| width(column).unwrap_or_default());
        for [name, schedule, next, runs] in &rows {
            let _ = writeln!(
                out,
                "  {name:<0$}  {schedule:<1$}  {next:<2$}  {runs}",
                widths[0], widths[1], widths[2]
            );
        }
    }

    fn render_problems(&self, out: &mut String) {
        for (name, outlook) in &self.tasks {
            match outlook {
                Outlook::Timer(_) => {}
                Outlook::Never { reason, .. } => {
                    let _ = write!(out, "\n\u{2717} {name} never runs: {reason}\n");
                }
                Outlook::Clock(clock) => {
                    if let Some(zone) = &clock.unknown_zone {
                        let _ = write!(
                            out,
                            "\n\u{2717} {name} runs in UTC: the time zone `{zone}` is unknown\n"
                        );
                    }
                    if let Some(burst) = clock.burst {
                        let _ = write!(
                            out,
                            "\n! {name} runs {burst} times in a row, one second apart.\n  \
                             The first of six fields is the second: write 0 there for one run.\n"
                        );
                    }
                }
            }
        }
    }

    fn render_clock_changes(&self, out: &mut String) {
        if self.clock_changes.is_empty() {
            return;
        }
        out.push_str("\nWhen the clocks change:\n");
        for change in &self.clock_changes {
            let what = if change.forward {
                "does not happen"
            } else {
                "happens twice"
            };
            let _ = writeln!(
                out,
                "  {} {}: {} {what}",
                change.date, change.zone, change.range
            );
            for effect in &change.effects {
                let _ = writeln!(out, "    {effect}");
            }
        }
    }

    fn render_together(&self, out: &mut String) {
        if self.together.is_empty() {
            return;
        }
        out.push_str("\nTasks that start in the same second:\n");
        for group in &self.together {
            let _ = writeln!(
                out,
                "  {}, {} (first {}): {}",
                count(group.names.len(), "task"),
                count(group.times, "time"),
                wall_clock(group.first, &TimeZone::UTC),
                group.names.join(", ")
            );
        }
    }
}

/// The schedule the scheduler runs, and the zone name it does not know. An
/// error is the reason it never runs.
fn resolve(expression: &str, zone: Option<&str>) -> Result<(CronForecast, Option<String>), String> {
    match CronForecast::new(expression, zone) {
        Ok(cron) => Ok((cron, None)),
        Err(CronForecastError::TimeZone(unknown)) => CronForecast::new(expression, None)
            .map(|cron| (cron, Some(unknown)))
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

fn clock_outlook(
    task: &Task,
    cron: &CronForecast,
    unknown_zone: Option<String>,
    from: Timestamp,
    runs: usize,
) -> Outlook {
    let Schedule::Cron { expression, zone } = &task.schedule else {
        unreachable!("only a cron schedule has a clock outlook");
    };
    let schedule = zone.as_ref().map_or_else(
        || expression.clone(),
        |zone| format!("{expression} ({zone})"),
    );
    let Some(next) = cron.next_after(from) else {
        return Outlook::Never {
            schedule,
            reason: "no date matches the expression".to_owned(),
        };
    };
    Outlook::Clock(ClockOutlook {
        schedule,
        unknown_zone,
        next: wall_clock(next, cron.zone()),
        runs,
        burst: burst(cron, from),
    })
}

/// The runs after `from` and up to `to`, at most `limit`.
fn runs_between(
    cron: &CronForecast,
    from: Timestamp,
    to: Timestamp,
    limit: usize,
) -> Vec<Timestamp> {
    std::iter::successors(cron.next_after(from), |last| cron.next_after(*last))
        .take_while(|run| *run <= to)
        .take(limit)
        .collect()
}

/// How many runs come one second apart before the task stops for longer than
/// that. `None` for a task with single runs, and for one that never stops.
fn burst(cron: &CronForecast, from: Timestamp) -> Option<usize> {
    // `from` can fall inside a burst, so count the one after it.
    let end_of_burst = |first: Timestamp| {
        let mut last = first;
        for length in 1..=MAX_BURST {
            let next = cron.next_after(last)?;
            if next.as_second() - last.as_second() > 1 {
                return Some((length, next));
            }
            last = next;
        }
        None
    };
    let (_, next) = end_of_burst(cron.next_after(from)?)?;
    let (length, _) = end_of_burst(next)?;
    (length > 1).then_some(length)
}

/// Record what each clock change of the next year does to one task.
fn add_clock_changes(
    changes: &mut BTreeMap<(Timestamp, String), ClockChange>,
    name: &str,
    (expression, zone): (&str, &str),
    cron: &CronForecast,
    from: Timestamp,
) {
    // The same expression in UTC gives the wall clock times it asks for.
    let Ok(wall) = CronForecast::new(expression, None) else {
        return;
    };
    let end = later(from, CLOCK_CHANGE_DAYS);
    for transition in cron.zone().following(from) {
        let at = transition.timestamp();
        if at > end {
            break;
        }
        let before = cron.zone().to_offset(plus(at, -1)).seconds();
        let after = transition.offset().seconds();
        let Some(effect) = effect(cron, &wall, at, before, after) else {
            continue;
        };
        let (low, high) = (before.min(after), before.max(after));
        let (start, stop) = (shift(at, low), shift(at, high));
        changes
            .entry((at, zone.to_owned()))
            .or_insert_with(|| ClockChange {
                zone: zone.to_owned(),
                date: start.strftime("%Y-%m-%d").to_string(),
                range: format!("{} to {}", hour(start), hour(stop)),
                forward: after > before,
                effects: Vec::new(),
            })
            .effects
            .push(format!("{name} {effect}"));
    }
}

/// What the clock change at `at` does to a schedule: `None` when it runs at
/// the pace of every other day.
fn effect(
    cron: &CronForecast,
    wall: &CronForecast,
    at: Timestamp,
    before: i32,
    after: i32,
) -> Option<String> {
    let length = i64::from((after - before).abs());
    if length == 0 {
        return None;
    }
    // Wall clock times of the affected range and of the ranges next to it.
    let low = shift(at, before.min(after));
    let planned = |start: Timestamp| -> Vec<i64> {
        let limit = usize::try_from(length).unwrap_or(usize::MAX);
        runs_between(wall, plus(start, -1), plus(start, length - 1), limit)
            .into_iter()
            .map(|run| run.as_second() - start.as_second())
            .collect()
    };
    let affected = planned(low);
    // An hourly task loses no hour and gains none: it keeps its pace.
    if affected.is_empty()
        || (planned(plus(low, -length)) == affected && planned(plus(low, length)) == affected)
    {
        return None;
    }
    let shown: Vec<String> = affected
        .iter()
        .take(3)
        .map(|offset| hour(plus(low, *offset)))
        .collect();
    let runs = match affected.len() {
        1 => format!("its {} run", shown[0]),
        n if n > shown.len() => format!("{n} runs from {}", shown[0]),
        _ => format!("its {} runs", shown.join(", ")),
    };
    if after > before {
        let moved =
            cron.next_after(plus(at, -1)) == Some(at) && !planned(plus(low, length)).contains(&0);
        return Some(if moved {
            format!("moves {runs} to {}", hour(shift(at, after)))
        } else {
            format!("skips {runs}")
        });
    }
    let again = runs_between(cron, plus(at, -1), plus(at, length - 1), affected.len());
    (!again.is_empty()).then(|| format!("repeats {runs}"))
}

/// The largest groups of tasks that start in the same second.
fn starts_together(tasks: &[Task], starts: BTreeMap<Timestamp, Vec<usize>>) -> Vec<Together> {
    let mut groups: HashMap<Vec<usize>, (usize, Timestamp)> = HashMap::new();
    for (at, group) in starts {
        if group.len() > 1 {
            groups.entry(group).or_insert((0, at)).0 += 1;
        }
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|(a, (_, a_first)), (b, (_, b_first))| {
        (b.len(), a_first, a).cmp(&(a.len(), b_first, b))
    });
    groups
        .into_iter()
        .take(MAX_TOGETHER)
        .map(|(group, (times, first))| Together {
            names: group.iter().map(|&i| tasks[i].name.clone()).collect(),
            times,
            first,
        })
        .collect()
}

/// `from` plus `days`.
fn later(from: Timestamp, days: i64) -> Timestamp {
    plus(from, days * 24 * 60 * 60)
}

/// `at` plus `seconds`, or the first or last instant there is.
fn plus(at: Timestamp, seconds: i64) -> Timestamp {
    at.checked_add(SignedDuration::from_secs(seconds))
        .unwrap_or(if seconds < 0 {
            Timestamp::MIN
        } else {
            Timestamp::MAX
        })
}

/// The wall clock at `at` in a zone `offset` seconds from UTC, as an instant
/// in UTC.
fn shift(at: Timestamp, offset: i32) -> Timestamp {
    plus(at, i64::from(offset))
}

/// `02:30`, or `02:30:15` when the second is not 0. `at` is in UTC.
fn hour(at: Timestamp) -> String {
    let format = if at.as_second() % 60 == 0 {
        "%H:%M"
    } else {
        "%H:%M:%S"
    };
    at.strftime(format).to_string()
}

/// `2026-12-31 03:00 EST`.
fn wall_clock(at: Timestamp, zone: &TimeZone) -> String {
    let offset: Offset = zone.to_offset(at);
    format!(
        "{} {} {}",
        shift(at, offset.seconds()).strftime("%Y-%m-%d"),
        hour(shift(at, offset.seconds())),
        zone.to_offset_info(at).abbreviation()
    )
}

/// `1 task`, `2 tasks`.
fn count(n: usize, noun: &str) -> String {
    let plural = if n == 1 { "" } else { "s" };
    format!("{n} {noun}{plural}")
}

#[cfg(test)]
mod tests;
