//! Which waiting job a worker process starts next, without running it.
//!
//! [`ForecastWorkers`] is the workers of one process on the real drain plan:
//! the same queue order (strict or weighted), pins, caps and reserved slots
//! that the job runtime applies. `autumn jobs forecast` is built on it.
//!
//! Needs the `job-forecast` feature.

use std::collections::{HashMap, VecDeque};

use super::queues::{
    QueueCursor, QueueLimits, QueueSchedule, normalize_queue_name, queue_may_claim,
};
use crate::config::JobConfig;

/// The workers of one process.
///
/// ```
/// use autumn_web::config::JobConfig;
/// use autumn_web::job::forecast::ForecastWorkers;
///
/// let config = JobConfig::default();
/// let mut workers = ForecastWorkers::new(&config, &["default".to_owned()]);
/// // The closure gives the next ready job of a queue, if there is one.
/// let (worker, job) = workers
///     .start(|queue| (queue == "default").then_some("job 1"))
///     .unwrap();
/// assert_eq!(job, "job 1");
/// workers.finish(worker);
/// ```
#[derive(Debug, Clone)]
pub struct ForecastWorkers {
    workers: Vec<Worker>,
    /// The workers that run no job, the one that waits longest first.
    idle: VecDeque<usize>,
    running: HashMap<String, usize>,
    limits: QueueLimits,
    uncovered: Vec<String>,
}

#[derive(Debug, Clone)]
struct Worker {
    /// Each worker takes its own turns through the weights.
    cursor: QueueCursor,
    /// The queue of the job it runs.
    queue: Option<String>,
}

impl ForecastWorkers {
    /// The workers that `config` starts. `declared` names the queues the
    /// app's jobs use; one that `config` does not list drains last.
    #[must_use]
    pub fn new(config: &JobConfig, declared: &[String]) -> Self {
        let (mut schedule, _) = QueueSchedule::effective(&config.queues, declared);
        let uncovered = schedule.retain_pinned(&config.pin);
        let mut limits = QueueLimits::from_config(&config.queues);
        limits.retain_queues(&schedule.names());
        let count = config.workers.max(1);
        let worker = Worker {
            cursor: schedule.cursor(),
            queue: None,
        };
        Self {
            workers: vec![worker; count],
            idle: (0..count).collect(),
            running: HashMap::new(),
            limits,
            uncovered,
        }
    }

    /// The queues that `jobs.pin` keeps this process away from.
    #[must_use]
    pub fn uncovered(&self) -> &[String] {
        &self.uncovered
    }

    /// Let one idle worker start a job. `next` is asked for the next ready
    /// job of each queue that has a free slot, in drain order, until it gives
    /// one. Returns the worker and that job.
    pub fn start<T>(&mut self, mut next: impl FnMut(&str) -> Option<T>) -> Option<(usize, T)> {
        let worker = *self.idle.front()?;
        let slots = self.workers.len();
        let busy = slots.saturating_sub(self.idle.len());
        let order = self.workers.get_mut(worker)?.cursor.next_order();
        let (queue, job) = order
            .iter()
            .filter(|queue| queue_may_claim(queue, &self.running, busy, &self.limits, slots))
            .find_map(|queue| next(queue).map(|job| (queue, job)))?;
        self.occupy(queue).map(|worker| (worker, job))
    }

    /// Put a job of `queue` on an idle worker, whatever the limits say.
    /// `None` when every worker is busy.
    pub fn occupy(&mut self, queue: &str) -> Option<usize> {
        let worker = self.idle.pop_front()?;
        let queue = normalize_queue_name(queue);
        let running = self.running.entry(queue.clone()).or_default();
        *running = running.saturating_add(1);
        self.workers.get_mut(worker)?.queue = Some(queue);
        Some(worker)
    }

    /// The job of `worker` has ended.
    pub fn finish(&mut self, worker: usize) {
        let job = self.workers.get_mut(worker).and_then(|w| w.queue.take());
        let Some(queue) = job else {
            return;
        };
        if let Some(running) = self.running.get_mut(&queue) {
            *running = running.saturating_sub(1);
        }
        self.idle.push_back(worker);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{JobQueue, JobQueuesConfig};

    fn config(workers: usize, queues: JobQueuesConfig) -> JobConfig {
        JobConfig {
            workers,
            queues,
            ..JobConfig::default()
        }
    }

    /// Starts jobs until no worker can, each queue giving one when `has` says
    /// so. Returns their queues.
    fn fill(workers: &mut ForecastWorkers, has: impl Fn(&str) -> bool) -> Vec<String> {
        std::iter::from_fn(|| {
            workers
                .start(|queue| has(queue).then(|| queue.to_owned()))
                .map(|(_, queue)| queue)
        })
        .collect()
    }

    #[test]
    fn a_strict_list_drains_in_order_and_an_unlisted_queue_last() {
        let config = config(1, JobQueuesConfig::strict_list(["high", "low"]));
        let mut workers = ForecastWorkers::new(&config, &["extra".to_owned()]);
        let mut asked = Vec::new();
        let started = workers.start(|queue| {
            asked.push(queue.to_owned());
            (queue == "extra").then_some(7)
        });
        assert_eq!(asked, ["high", "low", "extra"]);
        assert_eq!(started, Some((0, 7)));
        assert_eq!(workers.start(|_| Some(8)), None);
    }

    #[test]
    fn each_worker_takes_its_own_turns_through_the_weights() {
        let config = config(2, JobQueuesConfig::weighted([("a", 3), ("b", 1)]));
        let mut workers = ForecastWorkers::new(&config, &[]);
        let mut starts = HashMap::<(usize, String), usize>::new();
        let (held, _) = workers.start(|queue| Some(queue.to_owned())).unwrap();
        for _ in 0..40 {
            let (worker, queue) = workers.start(|queue| Some(queue.to_owned())).unwrap();
            workers.finish(worker);
            *starts.entry((worker, queue)).or_default() += 1;
        }
        let other = 1 - held;
        assert_eq!(starts[&(other, "a".to_owned())], 30);
        assert_eq!(starts[&(other, "b".to_owned())], 10);
    }

    #[test]
    fn caps_and_reserved_slots_hold() {
        let spec = |name, concurrency, reserved| JobQueue {
            concurrency,
            reserved,
            ..JobQueue::new(name, 1)
        };
        let config = config(
            6,
            JobQueuesConfig::weighted_specs(vec![
                spec("bulk", Some(2), None),
                spec("critical", None, Some(3)),
                spec("default", None, None),
            ]),
        );
        let mut workers = ForecastWorkers::new(&config, &[]);
        // Three slots are free for the others, and two of them may be bulk.
        let started = fill(&mut workers, |queue| queue != "critical");
        assert_eq!(started.len(), 3);
        assert_eq!(started.iter().filter(|q| *q == "bulk").count(), 2);
        assert_eq!(fill(&mut workers, |_| true), ["critical"; 3]);
    }

    #[test]
    fn a_pin_leaves_the_other_queues_alone() {
        let config = JobConfig {
            pin: vec!["low".to_owned()],
            ..config(2, JobQueuesConfig::strict_list(["high", "low"]))
        };
        let mut workers = ForecastWorkers::new(&config, &[]);
        assert_eq!(workers.uncovered(), ["high"]);
        assert_eq!(fill(&mut workers, |_| true), ["low", "low"]);
    }

    #[test]
    fn a_worker_is_freed_once() {
        let mut workers = ForecastWorkers::new(&config(1, JobQueuesConfig::default()), &[]);
        let worker = workers.occupy("default").unwrap();
        assert_eq!(workers.occupy("default"), None);
        workers.finish(worker);
        workers.finish(worker);
        workers.finish(9);
        assert_eq!(workers.occupy("default"), Some(worker));
        assert_eq!(workers.occupy("default"), None);
    }
}
