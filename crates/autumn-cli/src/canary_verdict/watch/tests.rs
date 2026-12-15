use std::io::Cursor;
use std::path::Path;

use super::*;

/// A small deterministic generator (xorshift64*), so the simulations replay.
struct Rng(u64);

impl Rng {
    fn next_unit(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let bits = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11;
        #[allow(clippy::cast_precision_loss)]
        let unit = bits as f64 / (1u64 << 53) as f64;
        unit
    }
}

/// Access-log lines: `slow` of every 100 requests take 90 ms, the rest
/// 10..40 ms; `failed` of every 100 answer 500. Both are spread through each
/// hundred rather than bunched at its start.
fn log(requests: usize, slow: usize, failed: usize) -> String {
    let mut out = String::new();
    for i in 0..requests {
        let ms = if (i * 37 + 11) % 100 < slow {
            90.0
        } else {
            10.0 + f64::from(u8::try_from(i % 31).unwrap())
        };
        let status = if (i * 7) % 100 < failed { 500 } else { 200 };
        let _ = writeln!(
            out,
            r#"{{"fields":{{"method":"GET","route":"/items","status":{status},"duration_ms":{ms}}}}}"#
        );
    }
    out
}

fn write(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn chernoff_upper_bounds_the_rate_and_never_returns_zero() {
    let zero = chernoff_upper(0, 1000, 0.01);
    assert!(
        (zero - (1.0 - 0.01f64.powf(1.0 / 1000.0))).abs() < 1e-3,
        "{zero}"
    );
    let bound = chernoff_upper(10, 1000, 0.01);
    assert!(bound > 0.01 && bound < 0.03, "{bound}");
    assert!(
        chernoff_upper(100, 10_000, 0.01) < bound,
        "more data, tighter bound"
    );
    assert!((chernoff_upper(5, 0, 0.01) - 1.0).abs() < f64::EPSILON);
    assert!(chernoff_upper(1000, 1000, 0.01) > 0.999);
}

#[test]
fn dkw_upper_adds_the_massart_margin() {
    let bound = dkw_upper(500, 10_000, 0.01);
    let margin = (100.0f64.ln() / 20_000.0).sqrt();
    assert!((bound - (0.05 + margin)).abs() < 1e-12);
    assert!((dkw_upper(10, 10, 0.01) - 1.0).abs() < f64::EPSILON);
    assert!((dkw_upper(0, 0, 0.01) - 1.0).abs() < f64::EPSILON);
}

#[test]
fn a_canary_at_the_reference_rate_rarely_raises_the_alarm() {
    // Ville's inequality: over the whole stream the alarm rate stays under
    // alpha, however long the stream is.
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (alpha, runs, flips) = (0.05, 2000, 2000);
    let mut alarms = 0;
    for _ in 0..runs {
        let mut test = Sequential::new(0.05, alpha);
        if (0..flips).any(|_| test.observe(rng.next_unit() < 0.05)) {
            alarms += 1;
        }
    }
    let rate = f64::from(alarms) / f64::from(runs);
    assert!(rate <= alpha, "false alarm rate {rate}");
}

#[test]
fn a_canary_at_ten_times_the_rate_raises_the_alarm_quickly() {
    let mut rng = Rng(7);
    let mut test = Sequential::new(0.01, 0.005);
    let at = (1..=2000).find(|_| test.observe(rng.next_unit() < 0.10));
    let at = at.expect("the alarm is raised");
    assert!(at < 300, "took {at} flips");
    assert!(test.observe(false), "the alarm stays raised");
}

#[test]
fn a_canary_below_the_rate_never_raises_the_alarm() {
    let mut test = Sequential::new(0.05, 0.01);
    for i in 0..100_000 {
        assert!(!test.observe(i % 100 == 0), "flip {i}");
    }
    assert!(test.log_evidence() < 0.0);
}

#[test]
fn a_reference_near_one_still_has_an_alternative() {
    let mut test = Sequential::new(0.9, 0.01);
    assert!((0..200).any(|_| test.observe(true)));
    // A reference of 1 can never be exceeded.
    let mut never = Sequential::new(1.0, 0.01);
    assert!(!(0..1000).any(|_| never.observe(true)));
}

#[test]
fn read_baseline_counts_slow_and_failed_requests() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = write(tmp.path(), "stable.log", &log(10_000, 3, 1));
    let baseline = read_baseline(&path, 0.95, 0.01).unwrap();
    assert_eq!(baseline.requests, 10_000);
    assert_eq!(baseline.with_status, 10_000);
    assert_eq!(baseline.server_errors, 100);
    assert!(baseline.threshold_ms < 90.0, "{baseline:?}");
    assert_eq!(
        baseline.slow, 300,
        "the 90 ms requests are above p95: {baseline:?}"
    );
}

#[test]
fn a_baseline_massed_on_one_value_keeps_the_slow_test_alive() {
    // The sketch reads the p95 of this log a little under 20 ms. Counting
    // against that estimate would call every 20 ms request slow, bound the
    // slow rate at 1 and leave a test that can never fire.
    let tmp = tempfile::TempDir::new().unwrap();
    let body = format!("1\n{}", "20\n".repeat(9999));
    let path = write(tmp.path(), "stable.log", &body);
    let baseline = read_baseline(&path, 0.95, 0.01).unwrap();
    assert!(
        (baseline.threshold_ms - 20.0).abs() < f64::EPSILON,
        "{baseline:?}"
    );
    assert_eq!(baseline.slow, 0);
    let mut watch = Watch::new(baseline, 0.01);
    assert!(watch.slow.can_alarm());
    let slow = "2000\n".repeat(100);
    assert_eq!(
        watch.follow(Cursor::new(slow), None).unwrap(),
        Some(Alarm::Slower)
    );
}

#[test]
fn render_says_when_a_test_cannot_fire() {
    let baseline = baseline_of("10\n20\n30\n");
    let watch = Watch::new(baseline, 0.01);
    assert!(!watch.slow.can_alarm());
    let report = watch.render(None);
    assert!(report.contains("cannot raise the alarm"), "{report}");
}

#[test]
fn read_baseline_of_bare_numbers_skips_the_error_test() {
    let tmp = tempfile::TempDir::new().unwrap();
    let body = (1..=1000).fold(String::new(), |mut body, ms| {
        let _ = writeln!(body, "{ms}");
        body
    });
    let path = write(
        tmp.path(),
        "stable.log",
        &format!("# header\n\n{body}garbage\n"),
    );
    let baseline = read_baseline(&path, 0.95, 0.01).unwrap();
    assert_eq!(baseline.requests, 1000);
    assert_eq!(baseline.with_status, 0);
    assert!((40..=60).contains(&baseline.slow), "{baseline:?}");
    let watch = Watch::new(baseline, 0.01);
    assert!(watch.errors.is_none());
    assert!((watch.slow.alpha() - 0.005).abs() < 1e-12);
}

#[test]
fn read_baseline_rejects_an_empty_or_missing_log() {
    let tmp = tempfile::TempDir::new().unwrap();
    let empty = write(tmp.path(), "empty.log", "# nothing\nno latency here\n");
    assert!(matches!(
        read_baseline(&empty, 0.95, 0.01),
        Err(WatchError::Empty)
    ));
    let missing = tmp.path().join("missing.log");
    assert!(matches!(
        read_baseline(&missing, 0.95, 0.01),
        Err(WatchError::Read {
            which: "baseline",
            ..
        })
    ));
}

fn baseline_of(body: &str) -> Baseline {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = write(tmp.path(), "stable.log", body);
    read_baseline(&path, 0.95, 0.01).unwrap()
}

#[test]
fn a_canary_that_fails_fast_is_stopped_long_before_its_log_ends() {
    let baseline = baseline_of(&log(20_000, 3, 1));
    let mut watch = Watch::new(baseline, 0.01);
    let alarm = watch.follow(Cursor::new(log(5000, 3, 20)), None).unwrap();
    assert_eq!(alarm, Some(Alarm::MoreErrors));
    assert!(watch.requests < 500, "stopped after {}", watch.requests);
    let report = watch.render(alarm);
    assert!(report.contains("MORE ERRORS after"), "{report}");
    assert!(
        watch
            .rollback_reason(Alarm::MoreErrors)
            .starts_with("autumn canary watch: 5xx ")
    );
}

#[test]
fn a_slow_canary_is_stopped_on_the_slow_test() {
    let baseline = baseline_of(&log(20_000, 3, 1));
    let mut watch = Watch::new(baseline, 0.01);
    let alarm = watch.follow(Cursor::new(log(5000, 30, 1)), None).unwrap();
    assert_eq!(alarm, Some(Alarm::Slower));
    assert!(watch.requests < 500, "stopped after {}", watch.requests);
    let report = watch.render(alarm);
    assert!(report.contains("SLOWER after"), "{report}");
    assert!(
        watch
            .rollback_reason(Alarm::Slower)
            .starts_with("autumn canary watch: slow ")
    );
}

#[test]
fn a_canary_like_stable_reads_to_the_end_without_an_alarm() {
    let baseline = baseline_of(&log(20_000, 3, 1));
    let mut watch = Watch::new(baseline, 0.01);
    let body = format!("{}not a request\n", log(20_000, 3, 1));
    let alarm = watch.follow(Cursor::new(body), None).unwrap();
    assert_eq!(alarm, None);
    assert_eq!(watch.requests, 20_000);
    assert_eq!(watch.unreadable, 1);
    let report = watch.render(None);
    assert!(report.contains("NO ALARM after 20000"), "{report}");
    assert!(report.contains("held no latency"), "{report}");
}

#[test]
fn max_requests_stops_the_watch_without_reading_further() {
    let baseline = baseline_of(&log(20_000, 3, 1));
    let mut watch = Watch::new(baseline, 0.01);
    // The bad requests come after the budget, so they are never read.
    let body = format!("{}{}", log(100, 3, 1), log(1000, 3, 50));
    assert_eq!(watch.follow(Cursor::new(body), Some(100)).unwrap(), None);
    assert_eq!(watch.requests, 100);
    let mut none = Watch::new(baseline, 0.01);
    assert_eq!(
        none.follow(Cursor::new(log(10, 3, 1)), Some(0)).unwrap(),
        None
    );
    assert_eq!(none.requests, 0);
}

#[test]
fn warmup_keeps_a_cold_start_burst_out_of_the_tests() {
    // A canary whose first ten requests are slow (cold caches) and the rest
    // like stable's.
    let baseline = baseline_of(&log(20_000, 3, 1));
    let burst: String = (0..10).map(|_| "900\n").collect();
    let body = format!("{burst}{}", log(2000, 3, 1));
    let mut cold = Watch::new(baseline, 0.01);
    assert_eq!(
        cold.follow(Cursor::new(body.clone()), None).unwrap(),
        Some(Alarm::Slower)
    );
    let mut warm = Watch::new(baseline, 0.01).with_warmup(10);
    assert_eq!(warm.follow(Cursor::new(body), None).unwrap(), None);
    assert_eq!(warm.requests, 2010);
    assert_eq!(warm.slow.trials(), 2000);
    assert!(
        warm.render(None)
            .contains("the first 10 not tested (warm-up)")
    );
}

#[test]
fn candidate_lines_without_a_status_feed_only_the_slow_test() {
    let baseline = baseline_of(&log(20_000, 3, 1));
    let mut watch = Watch::new(baseline, 0.01);
    let body = (0..300).fold(String::new(), |mut body, i| {
        let _ = writeln!(body, "{}", 10 + i % 31);
        body
    });
    assert_eq!(watch.follow(Cursor::new(body), None).unwrap(), None);
    let errors = watch.errors.as_ref().unwrap();
    assert_eq!(errors.trials(), 0);
    assert_eq!(watch.slow.trials(), 300);
}

#[test]
fn render_says_when_the_error_test_is_off() {
    let baseline = baseline_of("10\n20\n30\n");
    let watch = Watch::new(baseline, 0.01);
    let report = watch.render(None);
    assert!(report.contains("5xx      not tested"), "{report}");
    assert!(report.contains("p95"), "{report}");
}

#[test]
fn evidence_and_quantiles_format_readably() {
    assert_eq!(fmt_evidence(0.0), "1.0");
    assert_eq!(fmt_evidence(-1.0), "0.37");
    assert_eq!(fmt_evidence(30.0 * std::f64::consts::LN_10), "1e30");
    assert_eq!(fmt_quantile(0.95), "95");
    assert_eq!(fmt_quantile(0.995), "99.5");
}

fn opts<'a>(baseline: &'a Path, candidate: &'a Path, flag: Option<&'a Path>) -> WatchOptions<'a> {
    WatchOptions {
        baseline,
        candidate,
        significance: 0.01,
        slow_quantile: 0.95,
        accuracy: 0.01,
        max_requests: None,
        warmup: 0,
        rollback: flag.is_some(),
        flag_file: flag,
    }
}

#[test]
fn run_exits_two_and_writes_the_rollback_flag_on_an_alarm() {
    let tmp = tempfile::TempDir::new().unwrap();
    let stable = write(tmp.path(), "stable.log", &log(20_000, 3, 1));
    let canary = write(tmp.path(), "canary.log", &log(2000, 3, 25));
    let flag = tmp.path().join("flag.json");
    assert_eq!(run(&opts(&stable, &canary, Some(&flag))), EXIT_SLOWER);
    let written = std::fs::read_to_string(&flag).unwrap();
    assert!(written.contains("autumn canary watch: 5xx"), "{written}");
}

#[test]
fn run_exits_zero_on_a_healthy_canary() {
    let tmp = tempfile::TempDir::new().unwrap();
    let stable = write(tmp.path(), "stable.log", &log(20_000, 3, 1));
    let canary = write(tmp.path(), "canary.log", &log(2000, 3, 1));
    let flag = tmp.path().join("flag.json");
    assert_eq!(run(&opts(&stable, &canary, Some(&flag))), 0);
    assert!(!flag.exists());
}

#[test]
fn run_exits_one_on_unreadable_inputs() {
    let tmp = tempfile::TempDir::new().unwrap();
    let stable = write(tmp.path(), "stable.log", &log(100, 3, 1));
    let missing = tmp.path().join("missing.log");
    assert_eq!(run(&opts(Path::new("-"), Path::new("-"), None)), 1);
    assert_eq!(run(&opts(&missing, &stable, None)), 1);
    assert_eq!(run(&opts(&stable, &missing, None)), 1);
    assert_eq!(
        WatchError::BothStdin.to_string(),
        "--baseline and --candidate cannot both be `-` (standard input)"
    );
    assert!(WatchError::Empty.to_string().contains("no latency"));
    for (significance, slow_quantile) in [(0.0, 0.95), (1.0, 0.95), (0.01, 1.0), (0.01, f64::NAN)] {
        let opts = WatchOptions {
            significance,
            slow_quantile,
            ..opts(&stable, &stable, None)
        };
        assert_eq!(run(&opts), 1, "{significance} {slow_quantile}");
    }
    assert_eq!(
        WatchError::OutOfRange {
            option: "--slow-quantile",
            value: 1.5
        }
        .to_string(),
        "--slow-quantile must be between 0 and 1 (exclusive), got 1.5"
    );
}

#[test]
fn a_baseline_read_once_matches_the_same_log_from_a_file() {
    // A pipe can be read only once. The baseline from a one-shot reader
    // must equal the baseline from the same bytes on disk.
    let body = log(10_000, 3, 1);
    let tmp = tempfile::TempDir::new().unwrap();
    let path = write(tmp.path(), "stable.log", &body);
    let from_file = read_baseline(&path, 0.95, 0.01).unwrap();
    let from_pipe = read_baseline_from(Cursor::new(body), 0.95, 0.01).unwrap();
    assert_eq!(from_file, from_pipe);
    assert_eq!(from_pipe.requests, 10_000);
    assert_eq!(from_pipe.with_status, 10_000);
    assert!(matches!(
        read_baseline_from(Cursor::new("no latency\n"), 0.95, 0.01),
        Err(WatchError::Empty)
    ));
}

/// #4050: a stable log fed from a pipe (`<(kubectl logs …)`, a fifo,
/// `/dev/stdin`) was opened twice. The second open read nothing, so the
/// baseline had 0 requests and a canary answering only 500s got exit 0. On a
/// fifo the second open blocked forever.
#[cfg(unix)]
#[test]
fn a_baseline_from_a_named_pipe_still_raises_the_alarm() {
    let tmp = tempfile::TempDir::new().unwrap();
    let fifo = tmp.path().join("stable.fifo");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    let mut stable = String::new();
    for _ in 0..100 {
        stable.push_str("{\"duration_ms\":1,\"status\":200}\n");
    }
    let mut bad = String::new();
    for _ in 0..100 {
        bad.push_str("{\"duration_ms\":50,\"status\":500}\n");
    }
    let canary = write(tmp.path(), "canary.log", &bad);
    let writer = {
        let fifo = fifo.clone();
        std::thread::spawn(move || std::fs::write(fifo, stable))
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(run(&opts(&fifo, &canary, None)));
    });
    let code = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the watch must not block on a second open of the baseline pipe");
    writer.join().unwrap().unwrap();
    assert_eq!(code, EXIT_SLOWER);
}
