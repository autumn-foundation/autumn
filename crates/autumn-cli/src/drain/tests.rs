use super::*;
use crate::load_shed::{EXIT_REFUSED, read};
use crate::maintenance::plan::Gate;

/// 2026-12-28 12:00:00 UTC, in seconds.
const NOON: i64 = 1_798_459_200;

/// A log of `(route, start, end)` requests, in milliseconds after [`NOON`].
fn log(requests: &[(&str, i64, i64)]) -> String {
    let lines: Vec<String> = requests
        .iter()
        .map(|&(route, start, end)| {
            let at = jiff::Timestamp::from_millisecond(NOON * 1000 + end).unwrap();
            format!(
                r#"{{"timestamp":"{at}","fields":{{"method":"GET","route":"{route}","status":200,"duration_ms":{}.0,"request_id":"r"}}}}"#,
                end - start
            )
        })
        .collect();
    lines.join("\n")
}

fn traffic(requests: &[(&str, i64, i64)]) -> Traffic {
    let gate = Gate::new(&AutumnConfig::default(), false);
    read(&gate, log(requests).as_bytes()).unwrap()
}

const fn window(prestop: u64, timeout: u64, kill_after: Option<u64>) -> Window {
    Window {
        prestop,
        timeout,
        kill_after,
    }
}

fn assert_has(report: &str, text: &str) {
    assert!(report.contains(text), "no {text:?} in:\n{report}");
}

/// Stops the listener every 100 ms of the log and counts what each stop cuts.
fn by_hand(requests: &[(&str, i64, i64)], window_ms: i64) -> (f64, usize) {
    let first = requests.iter().map(|r| r.1).min().unwrap();
    let last = requests.iter().map(|r| r.2).max().unwrap();
    let stops: Vec<usize> = (first..last)
        .step_by(100)
        .map(|stop| {
            let cut =
                |&&(_, start, end): &&(&str, i64, i64)| start <= stop && end > stop + window_ms;
            requests.iter().filter(cut).count()
        })
        .collect();
    #[allow(clippy::cast_precision_loss)]
    let share = stops.iter().filter(|&&n| n > 0).count() as f64 / stops.len() as f64;
    (share, stops.into_iter().max().unwrap())
}

#[test]
fn the_share_and_the_worst_moment_are_what_stopping_at_every_moment_finds() {
    let requests = [
        ("/a", 0, 1_000),
        // Overlap, one inside the other, and one that only touches.
        ("/b", 2_000, 14_000),
        ("/b", 3_000, 9_000),
        ("/b", 4_000, 20_000),
        ("/b", 15_000, 21_000),
        ("/a", 99_000, 100_000),
    ];
    let traffic = traffic(&requests);
    for window_ms in [0, 500, 1_000, 4_000, 5_000, 6_000, 11_900, 12_000, 16_000] {
        let cuts = cuts(&traffic, window_ms * 1000);
        let (share, worst) = by_hand(&requests, window_ms);
        assert!(
            (cuts.share - share).abs() < 1e-9,
            "{window_ms}: {cuts:?} {share}"
        );
        assert_eq!(cuts.worst, worst, "{window_ms}");
    }
}

#[test]
fn a_request_as_long_as_the_window_finishes() {
    let traffic = traffic(&[("/a", 0, 5_000), ("/b", 0, 5_001)]);
    let cuts = cuts(&traffic, micros(5));
    assert_eq!(cuts.requests.len(), 1);
    assert_eq!(cuts.requests[0].end, (NOON + 5) * MICROS_PER_SEC + 1_000);
    assert_eq!(needed(&traffic), 6);
}

#[test]
fn the_platform_limit_counts_from_the_signal() {
    assert_eq!(window(5, 35, None).secs(), 35);
    // Kubernetes' 30 s less the 5 s before the listener stops.
    assert_eq!(window(5, 35, Some(30)).secs(), 25);
    assert_eq!(window(5, 35, Some(40)).secs(), 35);
    assert_eq!(window(5, 35, Some(40)).cut_short(), None);
    assert_eq!(window(5, 35, Some(39)).secs(), 34);
    assert_eq!(window(5, 35, Some(3)).secs(), 0);
}

#[test]
fn the_report_names_the_routes_the_worst_moment_and_the_fix() {
    let requests = [
        ("/", 0, 100),
        ("/reports", 60_000, 101_200),
        ("/reports", 70_000, 98_000),
        ("/export", 200_000, 226_000),
        ("/", 999_000, 1_000_000),
    ];
    let traffic = traffic(&requests);
    let (report, found) = render(&traffic, window(5, 35, Some(30)), "shop-1.log");
    assert!(found);
    assert_has(
        &report,
        "Drain replay: shop-1.log (5 request(s), 2026-12-28 12:00:00",
    );
    assert_has(
        &report,
        "25 s to finish (killed 30 s after the signal, and server.prestop_grace_secs takes 5 s",
    );
    // 16.2 s and 1 s of harmful moments; the second report's fall inside.
    assert_has(&report, "3 of 5 request(s) ran longer than that.");
    assert_has(
        &report,
        "A drain that starts at a random moment of this log cuts at least one in 1.72% of cases:",
    );
    assert_has(&report, "       2  GET /reports  (longest 41.2 s)\n");
    assert_has(&report, "       1  GET /export  (longest 26.0 s)\n");
    // Both reports run at 12:01:10, and the signal comes 5 s before that.
    assert_has(
        &report,
        "the signal: 2026-12-28 12:01:05.000000 UTC, which cuts 2.",
    );
    assert_has(
        &report,
        "set server.shutdown_timeout_secs = 42 and let the platform wait 47 s after the signal.",
    );
    assert_has(
        &report,
        "can take 40 s to stop, but the platform kills it after 30 s.",
    );

    // The app's own limit alone cuts one.
    let (report, found) = render(&traffic, window(5, 35, None), "a");
    assert!(found);
    assert_has(&report, "35 s to finish (server.shutdown_timeout_secs)");
    assert_has(&report, "1 of 5 request(s)");
    assert_has(
        &report,
        "To cut none of them, set server.shutdown_timeout_secs = 42. The",
    );
    assert_has(&report, "`--kill-after`");

    // The app would wait long enough; the platform does not.
    let (report, _) = render(&traffic, window(5, 60, Some(30)), "a");
    assert_has(
        &report,
        "To cut none of them, let the platform wait 65 s after the signal. The",
    );

    // The platform would wait long enough; the app does not.
    let (report, _) = render(&traffic, window(5, 35, Some(47)), "a");
    assert_has(
        &report,
        "To cut none of them, set server.shutdown_timeout_secs = 42. The",
    );
}

#[test]
fn a_kill_within_the_grace_cuts_what_runs_at_the_kill() {
    // Killed 3 s after the signal, 2 s before the listener would stop.
    let traffic = traffic(&[("/reports", 100_250, 110_000)]);
    let (report, found) = render(&traffic, window(5, 35, Some(3)), "a");
    assert!(found);
    assert_has(&report, "0 s to finish (killed 3 s after the signal");
    assert_has(&report, "takes 3 s of that");
    // The report starts at 12:01:40.25.
    assert_has(
        &report,
        "the signal: 2026-12-28 12:01:37.250000 UTC, which cuts 1.",
    );
}

#[test]
fn a_long_enough_window_cuts_nothing() {
    let requests = [("/reports", 0, 41_200)];
    let (report, found) = render(&traffic(&requests), window(5, 42, Some(47)), "a");
    assert!(!found);
    assert_has(
        &report,
        "No restart cuts a request of this log. The longest one needs 42 s.",
    );
    assert!(!report.contains('\u{26A0}'), "{report}");
    assert!(!report.contains("--kill-after"), "{report}");

    // Nothing is cut, but the two limits still do not fit.
    let (report, found) = render(&traffic(&[("/", 0, 10)]), window(5, 35, Some(30)), "a");
    assert!(!found);
    assert_has(&report, "the platform kills it after 30 s.");
}

#[test]
fn a_rare_cut_is_not_shown_as_never() {
    assert_eq!(percent(0.000_01), "under 0.01%");
    assert_eq!(percent(0.000_1), "0.01%");
    assert_eq!(percent(1.0), "100.00%");
}

#[test]
fn a_log_of_several_replicas_gets_a_warning() {
    let joined = traffic(&[("/", 60_000, 61_000), ("/", 0, 1_000)]);
    let (report, _) = render(&joined, window(5, 35, Some(40)), "a");
    assert_has(
        &report,
        "A restart is per replica: give each its own `--log`.",
    );
}

#[test]
fn the_limits_come_from_the_config_and_the_exit_code_from_the_logs() {
    let config: AutumnConfig =
        toml::from_str("[server]\nprestop_grace_secs = 2\nshutdown_timeout_secs = 10\n").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, seconds: i64| {
        let path = dir.path().join(name);
        std::fs::write(&path, log(&[("/", 0, seconds * 1000)])).unwrap();
        path
    };
    let (ten, eleven) = (file("10.log", 10), file("11.log", 11));
    let code = |logs: &[&PathBuf], timeout, kill_after| {
        let logs: Vec<PathBuf> = logs.iter().map(|&log| log.clone()).collect();
        run_with(&config, &logs, timeout, kill_after).map_or_else(|exit| exit.code(), |()| 0)
    };
    assert_eq!(code(&[&ten], None, None), 0);
    assert_eq!(code(&[&ten], None, Some(12)), 0);
    assert_eq!(code(&[&ten], None, Some(11)), EXIT_REFUSED);
    assert_eq!(code(&[&eleven, &ten], None, None), EXIT_REFUSED);
    assert_eq!(code(&[&eleven], Some(11), None), 0);
    assert_eq!(code(&[&dir.path().join("gone.log")], None, None), 1);
}
