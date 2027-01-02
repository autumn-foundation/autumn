//! The queues played forward, one start and one finish at a time.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap, VecDeque};

use autumn_web::config::JobConfig;
use autumn_web::job::forecast::ForecastWorkers;

use super::Snapshot;

/// What every run of the forecast shares.
pub struct Plan<'a> {
    pub snapshot: &'a Snapshot,
    /// The queues of the lanes, each once.
    pub queues: &'a [String],
    /// Queues that none of these workers drains.
    pub skipped: &'a BTreeSet<String>,
    /// The worker time of a job, per lane.
    pub times: &'a [i64],
    /// The length of the history that `arrivals` counts.
    pub history: i64,
    pub replicas: usize,
    /// The most jobs one run starts.
    pub max_starts: usize,
}

/// When each queue of [`Plan::queues`] had caught up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// `None` when it had not by `reached`, or when no worker drains it.
    pub caught_up: Vec<Option<i64>>,
    /// The time at which the run ended.
    pub reached: i64,
    /// Whether it ended because [`Plan::max_starts`] jobs had started. A queue
    /// that had not caught up may still do so soon after `reached`.
    pub cut_short: bool,
    skipped: Vec<bool>,
}

impl Outcome {
    /// Whether each drained queue had caught up by `limit`. `None` when the
    /// run was cut short before it could tell.
    pub fn all_by(&self, limit: i64) -> Option<bool> {
        let all = self
            .caught_up
            .iter()
            .zip(&self.skipped)
            .all(|(at, skipped)| *skipped || at.is_some_and(|at| at <= limit));
        (all || !self.cut_short || self.reached >= limit).then_some(all)
    }
}

/// A finish comes before a start at the same moment, so its slot is free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Event {
    /// A job of `lane` ends. `on` is its process and worker, or `None` for one
    /// outside the forecast.
    Finish {
        on: Option<(usize, usize)>,
        lane: usize,
    },
    /// A delayed job or a retry becomes ready.
    Due { lane: usize },
    /// The next new job of `Snapshot::arrivals[arrivals]` becomes ready.
    Arrive { arrivals: usize, period: i64 },
}

struct Lane {
    queue: usize,
    limit: usize,
    /// Its place in [`Backlog::groups`].
    group: usize,
    /// The times the waiting jobs became ready, oldest first.
    waiting: VecDeque<i64>,
}

/// Jobs with one name and one concurrency key. The runtime counts the running
/// ones together, also when a deploy has changed their queue or limit.
#[derive(Default)]
struct Group {
    running: usize,
    lanes: Vec<usize>,
}

/// The waiting jobs.
struct Backlog {
    lanes: Vec<Lane>,
    groups: Vec<Group>,
    /// Per queue, the oldest job of each lane that is under its limit.
    heads: Vec<BTreeSet<(i64, usize)>>,
    /// Per queue, every waiting job.
    waiting: Vec<usize>,
}

impl Backlog {
    fn new(lanes: &[super::Lane], index: &HashMap<&str, usize>) -> Self {
        let mut groups: Vec<Group> = Vec::new();
        let mut places = HashMap::new();
        let lanes = lanes
            .iter()
            .enumerate()
            .map(|(at, lane)| {
                let group = *places.entry((&lane.name, &lane.key)).or_insert_with(|| {
                    groups.push(Group::default());
                    groups.len() - 1
                });
                groups[group].lanes.push(at);
                Lane {
                    queue: index[lane.queue.as_str()],
                    limit: lane.limit.unwrap_or(usize::MAX),
                    group,
                    waiting: VecDeque::new(),
                }
            })
            .collect();
        Self {
            lanes,
            groups,
            heads: vec![BTreeSet::new(); index.len()],
            waiting: vec![0; index.len()],
        }
    }

    /// Lists the oldest job of `lane` when its limit lets it start, and only
    /// then.
    fn offer(&mut self, lane: usize) {
        let Lane {
            queue,
            limit,
            group,
            waiting,
        } = &self.lanes[lane];
        let Some(due) = waiting.front() else {
            return;
        };
        if self.groups[*group].running < *limit {
            self.heads[*queue].insert((*due, lane));
        } else {
            self.heads[*queue].remove(&(*due, lane));
        }
    }

    /// Counts a job of `lane` that starts or ends.
    fn count(&mut self, lane: usize, starts: bool) {
        let group = self.lanes[lane].group;
        let running = &mut self.groups[group].running;
        *running = if starts {
            *running + 1
        } else {
            running.saturating_sub(1)
        };
        for at in 0..self.groups[group].lanes.len() {
            self.offer(self.groups[group].lanes[at]);
        }
    }

    fn add(&mut self, lane: usize, due: i64) {
        self.lanes[lane].waiting.push_back(due);
        self.waiting[self.lanes[lane].queue] += 1;
        self.offer(lane);
    }

    /// The oldest job of `queue` that may start.
    fn take(&mut self, queue: usize) -> Option<usize> {
        let (_, lane) = self.heads[queue].pop_first()?;
        self.lanes[lane].waiting.pop_front();
        self.waiting[queue] -= 1;
        self.count(lane, true);
        Some(lane)
    }
}

/// Spreads the first jobs of many slow lanes over their periods, so that they
/// do not all come at the same moment (the golden ratio sequence).
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "a position inside a period needs no precision"
)]
fn phase(index: usize, period: i64) -> i64 {
    let share = (index as f64 + 0.5) * 0.618_033_988_749_894_9;
    (period as f64 * share.fract()) as i64
}

impl Plan<'_> {
    /// Plays until every queue has caught up, `horizon` has passed or
    /// [`Plan::max_starts`] jobs have started.
    pub fn play(&self, config: &JobConfig, new_jobs: bool, horizon: i64) -> Outcome {
        let index: HashMap<&str, usize> = self.queues.iter().map(String::as_str).zip(0..).collect();
        let mut backlog = Backlog::new(&self.snapshot.lanes, &index);
        let mut workers = vec![ForecastWorkers::new(config, self.queues); self.replicas];
        let mut events = self.running(&mut backlog, &mut workers);

        let mut queued = self.snapshot.queued.clone();
        queued.sort_by_key(|(_, due)| *due);
        for (lane, due) in queued {
            if due <= 0 {
                backlog.add(lane, due);
            } else {
                events.push(Reverse((due, Event::Due { lane })));
            }
        }
        if new_jobs {
            for (arrivals, new) in self.snapshot.arrivals.iter().enumerate() {
                if new.count <= 0.0 {
                    continue;
                }
                #[allow(clippy::cast_precision_loss, reason = "a length of days")]
                let period = super::round(self.history as f64 / new.count).max(1);
                let first = new.delay.saturating_add(phase(arrivals, period));
                events.push(Reverse((first, Event::Arrive { arrivals, period })));
            }
        }

        let skipped: Vec<bool> = self
            .queues
            .iter()
            .map(|queue| self.skipped.contains(queue))
            .collect();
        let mut caught_up: Vec<Option<i64>> = vec![None; self.queues.len()];
        let mut now = 0;
        let mut starts = 0;
        let mut cut_short = false;
        loop {
            starts += self.start(now, &index, &mut backlog, &mut workers, &mut events);
            for (at, waiting) in caught_up.iter_mut().zip(&backlog.waiting) {
                if *waiting == 0 && at.is_none() {
                    *at = Some(now);
                }
            }
            let done = caught_up
                .iter()
                .zip(&skipped)
                .all(|(at, skipped)| *skipped || at.is_some());
            if done || starts >= self.max_starts {
                cut_short = !done;
                break;
            }
            // Take every event of the next moment before the next start.
            let Some(next) = events.peek().map(|Reverse((at, _))| *at) else {
                now = horizon;
                break;
            };
            if next > horizon {
                now = horizon;
                break;
            }
            now = next;
            while let Some(Reverse((_, event))) =
                events.peek().copied().filter(|Reverse((at, _))| *at == now)
            {
                events.pop();
                match event {
                    Event::Finish { on, lane } => {
                        backlog.count(lane, false);
                        if let Some((process, worker)) = on {
                            workers[process].finish(worker);
                        }
                    }
                    Event::Due { lane } => backlog.add(lane, now),
                    Event::Arrive { arrivals, period } => {
                        backlog.add(self.snapshot.arrivals[arrivals].lane, now);
                        events.push(Reverse((now.saturating_add(period), event)));
                    }
                }
            }
        }
        for (at, skipped) in caught_up.iter_mut().zip(&skipped) {
            *at = at.filter(|_| !*skipped);
        }
        Outcome {
            caught_up,
            reached: now,
            cut_short,
            skipped,
        }
    }

    /// Puts the running jobs on the workers, one process after the other. A
    /// job that runs longer than its mean already is given the mean once more.
    fn running(
        &self,
        backlog: &mut Backlog,
        workers: &mut [ForecastWorkers],
    ) -> BinaryHeap<Reverse<(i64, Event)>> {
        let mut events = BinaryHeap::new();
        let mut process = 0;
        for &(lane, elapsed) in &self.snapshot.running {
            backlog.count(lane, true);
            let queue = &self.snapshot.lanes[lane].queue;
            let on = if self.skipped.contains(queue) {
                None
            } else {
                let count = workers.len();
                (0..count)
                    .map(|step| (process + step) % count)
                    .find_map(|process| Some((process, workers[process].occupy(queue)?)))
            };
            process = on.map_or(process, |(on, _)| on + 1);
            let time = self.times[lane];
            let left = Some(time - elapsed).filter(|left| *left > 0);
            events.push(Reverse((left.unwrap_or(time), Event::Finish { on, lane })));
        }
        events
    }

    /// Starts every job that may start at `now`, one per process and round.
    fn start(
        &self,
        now: i64,
        index: &HashMap<&str, usize>,
        backlog: &mut Backlog,
        workers: &mut [ForecastWorkers],
        events: &mut BinaryHeap<Reverse<(i64, Event)>>,
    ) -> usize {
        let mut starts = 0;
        loop {
            let before = starts;
            for (process, workers) in workers.iter_mut().enumerate() {
                let started =
                    workers.start(|queue| index.get(queue).and_then(|at| backlog.take(*at)));
                if let Some((worker, lane)) = started {
                    let end = now.saturating_add(self.times[lane]);
                    let on = Some((process, worker));
                    events.push(Reverse((end, Event::Finish { on, lane })));
                    starts += 1;
                }
            }
            if starts == before {
                return starts;
            }
        }
    }
}
