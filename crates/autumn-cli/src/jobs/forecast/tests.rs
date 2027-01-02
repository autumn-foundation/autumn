use super::*;
use autumn_web::config::{JobQueue, JobQueuesConfig};

fn options() -> ForecastOptions {
    ForecastOptions {
        workers: None,
        replicas: Some(1),
        within: Duration::from_hours(24),
        history: Duration::from_hours(24),
        run_times: Vec::new(),
    }
}

fn config(workers: usize, queues: JobQueuesConfig) -> JobConfig {
    JobConfig {
        workers,
        queues,
        ..JobConfig::default()
    }
}

fn one_queue(workers: usize) -> JobConfig {
    config(workers, JobQueuesConfig::default())
}

/// A table under construction. Each lane is `(queue, name, limit)`.
#[derive(Default)]
struct Table(Snapshot);

impl Table {
    fn lane(&mut self, queue: &str, name: &str, limit: Option<usize>) -> usize {
        self.0.lanes.push(Lane {
            queue: queue.to_owned(),
            name: name.to_owned(),
            key: None,
            limit,
        });
        self.0.lanes.len() - 1
    }

    fn takes(&mut self, name: &str, seconds: u32) {
        let job = History {
            runs: 10,
            micros: f64::from(seconds) * 1e6,
        };
        self.0.history.insert(name.to_owned(), job);
    }

    fn wait(&mut self, lane: usize, count: usize) {
        self.0.queued.extend((0..count).map(|_| (lane, -SECOND)));
    }

    fn arrive(&mut self, lane: usize, count: f64, delay: i64) {
        self.0.arrivals.push(Arrivals { lane, count, delay });
    }
}

fn row<'a>(answer: &'a Forecast, queue: &str) -> &'a Row {
    answer.rows.iter().find(|row| row.queue == queue).unwrap()
}

fn caught_up(answer: &Forecast, queue: &str) -> Option<i64> {
    row(answer, queue).caught_up
}

#[test]
fn a_backlog_is_gone_when_its_last_job_has_started() {
    let mut table = Table::default();
    let lane = table.lane("default", "send", None);
    table.takes("send", 10);
    table.wait(lane, 9);
    let answer = forecast(&table.0, &one_queue(2), &options()).unwrap();
    // Two start at once, and two more every ten seconds: the ninth at 40 s.
    assert_eq!(caught_up(&answer, "default"), Some(40 * SECOND));
    assert_eq!(row(&answer, "default").waiting, 9);
    assert_eq!(answer.enough, None);

    let two = ForecastOptions {
        replicas: Some(2),
        ..options()
    };
    let answer = forecast(&table.0, &one_queue(2), &two).unwrap();
    assert_eq!(caught_up(&answer, "default"), Some(20 * SECOND));
}

#[test]
fn new_jobs_make_it_later_and_too_many_make_it_never() {
    let mut table = Table::default();
    let lane = table.lane("default", "send", None);
    table.takes("send", 1);
    table.wait(lane, 3600);
    // Half of what one worker does in a day.
    table.arrive(lane, 43_200.0, 0);
    let answer = forecast(&table.0, &one_queue(1), &options()).unwrap();
    let row = row(&answer, "default");
    assert_eq!(row.alone, Some(3599 * SECOND));
    let with_new = row.caught_up.unwrap();
    assert!((with_new - 7200 * SECOND).abs() <= 3 * SECOND, "{with_new}");
    assert!((answer.load - 0.5).abs() < 1e-9);
    assert!((row.per_minute - 30.0).abs() < 1e-9);

    table.0.arrivals[lane].count = 129_600.0;
    let answer = forecast(&table.0, &one_queue(1), &options()).unwrap();
    assert_eq!(caught_up(&answer, "default"), None);
    assert_eq!(answer.late(), ["default"]);
    assert_eq!(answer.enough, Some(Enough::Workers(2)));
    let report = render(&answer);
    assert!(
        report.contains("not within 1d (in 59m59s with no new jobs)"),
        "{report}"
    );
    assert!(report.contains("New jobs fill 150% of the worker time."));
    assert!(report.contains("2 workers in each process would be enough (now 1)."));
}

#[test]
fn a_burst_is_not_the_usual_rate() {
    let mut table = Table::default();
    let one = table.lane("default", "send", Some(1));
    table.0.lanes[one].key = Some("shop 1".to_owned());
    let two = table.lane("default", "send", Some(1));
    table.0.lanes[two].key = Some("shop 2".to_owned());
    let later = table.lane("default", "remind", None);
    let came = |lane, slice, count| Came {
        lane,
        delayed: lane == later,
        slice,
        count,
        delay: if lane == later { count * HOUR } else { 0 },
    };
    // 10 in each slice, half of them per shop, and 500 more in the last one.
    let mut all: Vec<Came> = (0..12)
        .flat_map(|slice| [came(one, slice, 5), came(two, slice, 5)])
        .collect();
    all.push(came(one, 0, 250));
    all.push(came(two, 0, 250));
    all.extend((0..12).map(|slice| came(later, slice, 2)));
    let arrivals = steady(&table.0.lanes, &all);
    let counts: Vec<i64> = arrivals.iter().map(|new| round(new.count)).collect();
    assert_eq!(counts, [60, 60, 24]);
    assert_eq!(arrivals[later].delay, HOUR);

    // One job in the whole history is no rate at all.
    let rare = steady(&table.0.lanes, &[came(one, 3, 1)]);
    assert!(rare[0].count.abs() < 1e-9);
}

#[test]
fn a_burst_of_one_key_leaves_the_rate_of_the_others() {
    let mut table = Table::default();
    let usual = table.lane("default", "send", Some(1));
    table.0.lanes[usual].key = Some("shop 1".to_owned());
    let burst = table.lane("default", "send", Some(1));
    table.0.lanes[burst].key = Some("shop 2".to_owned());
    let came = |lane, slice, count| Came {
        lane,
        delayed: false,
        slice,
        count,
        delay: 0,
    };
    let mut all: Vec<Came> = (0..12).map(|slice| came(usual, slice, 10)).collect();
    all.push(came(burst, 4, 1200));
    let arrivals = steady(&table.0.lanes, &all);
    let counts: Vec<i64> = arrivals.iter().map(|new| round(new.count)).collect();
    assert_eq!(counts, [120, 0]);
}

#[test]
fn a_forecast_that_stops_early_does_not_call_a_queue_late() {
    let mut table = Table::default();
    let lane = table.lane("default", "send", None);
    table.takes("send", 10);
    table.wait(lane, 1000);
    // 2 workers need 4990 s, and 100 starts take them to 490 s.
    let config = one_queue(2);
    let answer = forecast_up_to(100, &table.0, &config, &options()).unwrap();
    assert!(answer.late().is_empty());
    assert_eq!(answer.undecided(), ["default"]);
    let report = render(&answer);
    assert!(report.contains("not within 8m10s"), "{report}");
    assert!(
        report.contains("Too many jobs to say whether these catch up within 1d: default."),
        "{report}"
    );
    assert!(
        !report.contains("workers in each process would"),
        "{report}"
    );
    assert!(!report.contains("More workers"), "{report}");
    assert!(!report.contains("Every queue"), "{report}");

    // Past the limit it is late, however early the forecast stops after it.
    let soon = ForecastOptions {
        within: Duration::from_mins(5),
        ..options()
    };
    let answer = forecast_up_to(100, &table.0, &config, &soon).unwrap();
    assert_eq!(answer.late(), ["default"]);
    assert!(answer.undecided().is_empty());
    // More workers reach the limit of starts before the five minutes.
    assert_eq!(answer.enough, None);
    let report = render(&answer);
    assert!(
        report.contains("Too many jobs to say how many workers would be enough."),
        "{report}"
    );
}

#[test]
fn a_strict_list_starves_the_lower_queue_and_weights_do_not() {
    let mut table = Table::default();
    let high = table.lane("high", "pay", None);
    let low = table.lane("low", "thumb", None);
    table.takes("pay", 10);
    table.takes("thumb", 10);
    table.wait(high, 20);
    table.wait(low, 5);
    let strict = config(1, JobQueuesConfig::strict_list(["high", "low"]));
    let answer = forecast(&table.0, &strict, &options()).unwrap();
    assert_eq!(caught_up(&answer, "high"), Some(190 * SECOND));
    assert_eq!(caught_up(&answer, "low"), Some(240 * SECOND));

    let weighted = config(1, JobQueuesConfig::weighted([("high", 1), ("low", 1)]));
    let answer = forecast(&table.0, &weighted, &options()).unwrap();
    assert_eq!(caught_up(&answer, "low"), Some(90 * SECOND));
    assert_eq!(caught_up(&answer, "high"), Some(240 * SECOND));
}

#[test]
fn a_queue_cap_holds_and_no_number_of_workers_helps() {
    let mut table = Table::default();
    let bulk = table.lane("bulk", "index", None);
    table.takes("index", 60);
    table.wait(bulk, 21);
    let capped = JobQueue {
        concurrency: Some(2),
        ..JobQueue::new("bulk", 1)
    };
    let config = config(8, JobQueuesConfig::weighted_specs(vec![capped]));
    let opts = ForecastOptions {
        within: Duration::from_mins(5),
        ..options()
    };
    let answer = forecast(&table.0, &config, &opts).unwrap();
    assert_eq!(caught_up(&answer, "bulk"), Some(600 * SECOND));
    assert_eq!(answer.enough, Some(Enough::Never));
    let report = render(&answer);
    assert!(
        report.contains("Not caught up within 5m: bulk."),
        "{report}"
    );
    assert!(report.contains("More workers do not help"), "{report}");
}

#[test]
fn a_concurrency_limit_holds_its_own_jobs_back_only() {
    let mut table = Table::default();
    let limited = table.lane("default", "sync", Some(1));
    let free = table.lane("default", "send", None);
    table.takes("sync", 10);
    table.takes("send", 10);
    // The limited jobs are the older ones.
    table.0.queued.extend([(limited, -9 * SECOND); 4]);
    table.0.queued.extend([(free, -SECOND); 3]);
    let answer = forecast(&table.0, &one_queue(4), &options()).unwrap();
    // `send` fills the other three workers at once; `sync` runs one by one.
    assert_eq!(caught_up(&answer, "default"), Some(30 * SECOND));
    assert_eq!(row(&answer, "default").oldest, 9 * SECOND);
}

#[test]
fn one_concurrency_key_is_counted_across_queues_and_limits() {
    let mut table = Table::default();
    // A deploy moved `sync` to another queue and raised its limit.
    let old = table.lane("default", "sync", Some(1));
    let new = table.lane("bulk", "sync", Some(2));
    table.takes("sync", 10);
    table.0.running.push((new, 0));
    table.wait(old, 1);
    table.wait(new, 2);
    let config = config(4, JobQueuesConfig::strict_list(["bulk", "default"]));
    let answer = forecast(&table.0, &config, &options()).unwrap();
    // `bulk` holds both places until 10 s and one until 20 s.
    assert_eq!(caught_up(&answer, "bulk"), Some(10 * SECOND));
    assert_eq!(caught_up(&answer, "default"), Some(20 * SECOND));
}

#[test]
fn a_pinned_tier_needs_no_run_time_of_another_queue() {
    let mut table = Table::default();
    let critical = table.lane("critical", "pay", None);
    let bulk = table.lane("bulk", "index", None);
    table.wait(critical, 2);
    table.wait(bulk, 5);
    table.0.running.push((bulk, 0));
    let pinned = JobConfig {
        pin: vec!["critical".to_owned()],
        ..one_queue(1)
    };
    let given = ForecastOptions {
        run_times: vec![("pay".to_owned(), Duration::from_secs(7))],
        ..options()
    };
    let answer = forecast(&table.0, &pinned, &given).unwrap();
    assert_eq!(caught_up(&answer, "critical"), Some(7 * SECOND));
    assert!(answer.guessed.is_empty());
    assert!(forecast(&table.0, &pinned, &options()).is_err());
}

#[test]
fn running_jobs_hold_their_worker_and_their_limit() {
    let mut table = Table::default();
    let lane = table.lane("default", "sync", Some(1));
    table.takes("sync", 10);
    table.0.running.push((lane, 4 * SECOND));
    table.wait(lane, 1);
    let answer = forecast(&table.0, &one_queue(4), &options()).unwrap();
    assert_eq!(caught_up(&answer, "default"), Some(6 * SECOND));

    // A run past its mean is given the mean once more.
    table.0.running[0].1 = 25 * SECOND;
    let answer = forecast(&table.0, &one_queue(4), &options()).unwrap();
    assert_eq!(caught_up(&answer, "default"), Some(10 * SECOND));
}

#[test]
fn the_running_jobs_say_how_many_processes_there_are() {
    let mut table = Table::default();
    let lane = table.lane("default", "send", None);
    table.takes("send", 10);
    table.0.running = vec![(lane, 0); 5];
    let guess = ForecastOptions {
        replicas: None,
        ..options()
    };
    let answer = forecast(&table.0, &one_queue(2), &guess).unwrap();
    assert_eq!((answer.replicas, answer.overfull), (3, None));
    assert!(render(&answer).contains("3 processes with 2 workers each, judged by the jobs"));

    let answer = forecast(&table.0, &one_queue(2), &options()).unwrap();
    assert_eq!((answer.replicas, answer.overfull), (1, Some(5)));
    assert!(render(&answer).contains("5 jobs run now, more than these workers can hold"));
}

#[test]
fn a_delayed_job_takes_a_worker_only_when_it_is_due() {
    let mut table = Table::default();
    let high = table.lane("high", "pay", None);
    let low = table.lane("low", "thumb", None);
    table.takes("pay", 100);
    table.takes("thumb", 10);
    table.0.queued.push((high, 15 * SECOND));
    table.wait(low, 4);
    let strict = config(1, JobQueuesConfig::strict_list(["high", "low"]));
    let answer = forecast(&table.0, &strict, &options()).unwrap();
    // Two low jobs, the delayed high one at 20 s, then the other two.
    assert_eq!(caught_up(&answer, "low"), Some(130 * SECOND));
    assert_eq!(row(&answer, "high").waiting, 0);

    // A low job that is ready now does not wait for it.
    table.0.queued.truncate(2);
    let answer = forecast(&table.0, &strict, &options()).unwrap();
    assert_eq!(caught_up(&answer, "low"), Some(0));

    // New delayed jobs come after their delay, not at once.
    table.0.queued.remove(0);
    table.wait(low, 3);
    table.arrive(high, 86_400.0, HOUR);
    let answer = forecast(&table.0, &strict, &options()).unwrap();
    assert_eq!(caught_up(&answer, "low"), Some(30 * SECOND));
}

#[test]
fn a_pinned_tier_answers_for_its_own_queues() {
    let mut table = Table::default();
    let bulk = table.lane("bulk", "index", None);
    let critical = table.lane("critical", "pay", None);
    table.takes("index", 10);
    table.takes("pay", 10);
    table.wait(bulk, 1000);
    table.0.running = vec![(bulk, 0); 7];
    table.wait(critical, 2);
    table.arrive(bulk, 1_000_000.0, 0);
    let pinned = JobConfig {
        pin: vec!["critical".to_owned()],
        ..one_queue(1)
    };
    let guess = ForecastOptions {
        replicas: None,
        ..options()
    };
    let answer = forecast(&table.0, &pinned, &guess).unwrap();
    assert_eq!(answer.rows.len(), 1);
    assert_eq!(caught_up(&answer, "critical"), Some(10 * SECOND));
    assert_eq!((answer.replicas, answer.overfull), (1, None));
    assert!(answer.load.abs() < 1e-9);
    assert!(answer.late().is_empty());
    assert!(render(&answer).contains("jobs.pin keeps these workers away from: bulk"));
}

#[test]
fn a_job_without_history_takes_the_mean_or_the_given_time() {
    let mut table = Table::default();
    let lane = table.lane("default", "new_job", None);
    table.wait(lane, 2);
    let error = forecast(&table.0, &one_queue(1), &options()).unwrap_err();
    assert!(error.to_string().contains("--run-time new_job=2s"));

    table.takes("send", 30);
    table.0.history.get_mut("send").unwrap().runs = 30;
    table.takes("sync", 10);
    let answer = forecast(&table.0, &one_queue(1), &options()).unwrap();
    assert_eq!(caught_up(&answer, "default"), Some(25 * SECOND));
    let report = render(&answer);
    assert!(
        report.contains("`new_job` has not finished in that time. Counted as 25s"),
        "{report}"
    );

    let given = ForecastOptions {
        run_times: vec![("new_job".to_owned(), Duration::from_secs(7))],
        ..options()
    };
    let answer = forecast(&table.0, &one_queue(1), &given).unwrap();
    assert_eq!(caught_up(&answer, "default"), Some(7 * SECOND));
    assert!(answer.guessed.is_empty());
}

#[test]
fn the_number_of_workers_is_the_smallest_that_is_enough() {
    let mut table = Table::default();
    let lane = table.lane("default", "send", None);
    table.takes("send", 60);
    table.wait(lane, 100);
    let opts = ForecastOptions {
        within: Duration::from_mins(10),
        ..options()
    };
    let answer = forecast(&table.0, &one_queue(1), &opts).unwrap();
    // The last job starts within ten minutes when 11 rounds hold them all.
    assert_eq!(answer.enough, Some(Enough::Workers(10)));
    let enough = forecast(&table.0, &one_queue(10), &opts).unwrap();
    assert!(enough.late().is_empty());
    assert!(
        !forecast(&table.0, &one_queue(9), &opts)
            .unwrap()
            .late()
            .is_empty()
    );
}

#[test]
fn an_empty_table_and_an_idle_queue_are_fine() {
    let answer = forecast(&Snapshot::default(), &one_queue(2), &options()).unwrap();
    assert!(answer.late().is_empty());
    let report = render(&answer);
    assert!(
        report.contains("No job waits, runs or came in that time."),
        "{report}"
    );
    assert!(!report.contains("Queue "), "{report}");

    let mut table = Table::default();
    let lane = table.lane("default", "send", None);
    table.takes("send", 1);
    table.arrive(lane, 1440.0, 0);
    let report = render(&forecast(&table.0, &one_queue(2), &options()).unwrap());
    assert!(report.contains("1.0  now\n"), "{report}");
    assert!(
        report.contains("Every queue catches up within 1d."),
        "{report}"
    );
}

#[test]
fn lengths_and_arguments() {
    for (micros, text) in [
        (0, "0ms"),
        (1, "1ms"),
        (850_000, "850ms"),
        (1_200_000, "1.2s"),
        (45 * SECOND, "45s"),
        (HOUR, "1h"),
        (HOUR + 90 * SECOND, "1h1m"),
        (2 * DAY + 5 * HOUR, "2d5h"),
    ] {
        assert_eq!(length(micros), text);
    }
    assert_eq!(parse_length("30m"), Ok(Duration::from_mins(30)));
    for bad in ["59s", "8d", "", "soon"] {
        assert_eq!(parse_length(bad), Err(InvalidLength), "{bad}");
    }
    assert_eq!(
        parse_run_time("send=500ms"),
        Ok(("send".to_owned(), Duration::from_millis(500)))
    );
    for bad in ["send", "=2s", "send=", "send=0s"] {
        assert_eq!(parse_run_time(bad), Err(InvalidRunTime), "{bad}");
    }
}
