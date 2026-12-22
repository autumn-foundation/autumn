use super::*;

fn timestamp(line: &str) -> Option<jiff::Timestamp> {
    LogLine::parse(line)?.timestamp()
}
use autumn_web::slo::{SliKind, SloConfig, validate};

/// 2026-12-13T09:00:00Z.
const T0: i64 = 1_797_152_400;

fn slo(name: &str, objective: f64, sli: SliKind, threshold_ms: Option<u64>) -> Slo {
    validate(&[SloConfig {
        name: name.to_owned(),
        objective,
        sli,
        route: None,
        threshold_ms,
        description: None,
    }])
    .expect("valid SLO")
    .remove(0)
}

fn availability() -> Slo {
    slo("api", 99.9, SliKind::Availability, None)
}

fn stamp(minute: i64, second: i64) -> String {
    jiff::Timestamp::from_second(T0 + minute * 60 + second)
        .expect("in range")
        .to_string()
}

fn json(minute: i64, second: i64, status: u16, ms: f64) -> String {
    format!(
        r#"{{"timestamp":"{}","level":"INFO","fields":{{"message":"request served","method":"GET","route":"/api","status":{status},"duration_ms":{ms}}},"target":"autumn_web::access"}}"#,
        stamp(minute, second)
    )
}

/// `per_minute` requests in each of `minutes`; `bad(minute)` of them 5xx.
fn traffic(minutes: i64, per_minute: i64, bad: impl Fn(i64) -> i64) -> Vec<String> {
    let mut lines = Vec::new();
    for minute in 0..minutes {
        for n in 0..per_minute {
            let status = if n < bad(minute) { 500 } else { 200 };
            lines.push(json(minute, n % 60, status, 5.0));
        }
    }
    lines
}

/// Two hours at 60 requests a minute; half of them fail from minute 70 to 79.
fn incident() -> Vec<String> {
    traffic(120, 60, |m| if (70..80).contains(&m) { 30 } else { 0 })
}

fn run_replay(slos: &[Slo], lines: &[String]) -> Replay {
    replay(slos, lines.join("\n").as_bytes()).expect("in-memory read")
}

fn minute(offset: i64) -> i64 {
    T0 / 60 + offset
}

#[test]
fn every_burn_window_has_a_length_in_minutes() {
    let lengths: Vec<_> = BURN_WINDOWS
        .iter()
        .map(|w| (window_minutes(w.long), window_minutes(w.short)))
        .collect();
    assert_eq!(
        lengths,
        [
            (Some(60), Some(5)),
            (Some(360), Some(30)),
            (Some(4320), Some(360)),
        ]
    );
    for bad in ["", "m", "0m", "-5m", "5s", "5", "xh"] {
        assert_eq!(window_minutes(bad), None, "{bad:?}");
    }
}

#[test]
fn timestamps_come_from_json_and_text_lines() {
    let at: jiff::Timestamp = "2026-12-13T09:00:01.5Z".parse().unwrap();
    assert_eq!(
        timestamp(r#"{"timestamp":"2026-12-13T09:00:01.5Z","fields":{}}"#),
        Some(at)
    );
    assert_eq!(
        timestamp("2026-12-13T09:00:01.5Z  INFO request served route=/a status=200"),
        Some(at)
    );
    assert_eq!(
        timestamp("\u{1b}[2m2026-12-13T09:00:01.5Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m request"),
        Some(at)
    );
    assert_eq!(timestamp(r#"{"fields":{}}"#), None);
    assert_eq!(timestamp("INFO request served route=/a"), None);
}

#[test]
fn an_incident_fires_both_pages_and_reports_when_they_resolve() {
    let replay = run_replay(&[availability()], &incident());
    assert_eq!(replay.requests, 7200);
    assert_eq!(replay.span, Some((minute(0), minute(119))));
    let api = &replay.slos[0];
    assert_eq!((api.events, api.bad), (7200, 300));

    // 14.4x over 1h/5m: the long window passes 1.44 % with the second bad
    // minute (60 / 3600), so it fires when minute 71 ends; the 5m window is
    // clear when minute 84 ends.
    let fast = &api.alerts[0];
    assert!(fast.evaluated);
    assert_eq!(fast.firings.len(), 1);
    let firing = &fast.firings[0];
    assert_eq!(firing.start, minute(72));
    assert_eq!(firing.end, Some(minute(85)));
    assert!((firing.peak_burn - 300_000.0 / 3600.0).abs() < 1e-9);
    assert!(!firing.partial_window);

    // 6x over 6h/30m: the log is only 2h, so the long window is the log so
    // far. 30 of 4260 is above 0.6 % already when the first bad minute ends.
    let slow = &api.alerts[1];
    assert_eq!(slow.firings.len(), 1);
    let firing = &slow.firings[0];
    assert_eq!(firing.start, minute(71));
    assert_eq!(firing.end, Some(minute(110)));
    assert!((firing.peak_burn - 300_000.0 / 4800.0).abs() < 1e-9);
    assert!(firing.partial_window);

    // 1x over 3d/6h needs six hours of log before its first evaluation.
    assert!(!api.alerts[2].evaluated);
    assert!(api.alerts[2].firings.is_empty());
    assert!(replay.paged());
}

#[test]
fn a_firing_is_never_reported_before_the_events_that_caused_it() {
    // Every failure lands in the last second of minute 10.
    let mut lines = traffic(20, 10, |_| 0);
    for n in 0..10 {
        lines.push(json(10, 59, 500, 1.0 + f64::from(n)));
    }
    let replay = run_replay(&[availability()], &lines);
    let firing = &replay.slos[0].alerts[0].firings[0];
    assert_eq!(
        firing.start,
        minute(11),
        "fires at 09:11:00, after 09:10:59"
    );
    assert_eq!(
        firing.end,
        Some(minute(16)),
        "clear once minute 15 has ended"
    );
}

#[test]
fn a_healthy_log_stays_quiet() {
    let replay = run_replay(&[availability()], &traffic(120, 60, |_| 0));
    let alerts = &replay.slos[0].alerts;
    assert!(alerts[0].evaluated && alerts[0].firings.is_empty());
    assert!(alerts[1].evaluated && alerts[1].firings.is_empty());
    assert!(!replay.paged());
}

#[test]
fn an_alert_is_not_evaluated_before_its_short_window_is_covered() {
    let replay = run_replay(&[availability()], &traffic(20, 10, |_| 10));
    let alerts = &replay.slos[0].alerts;
    assert!(alerts[0].evaluated, "5m is covered");
    assert_eq!(alerts[0].firings[0].start, minute(5));
    assert!(!alerts[1].evaluated, "30m is not");
    assert!(alerts[1].firings.is_empty());
}

#[test]
fn the_threshold_is_strict_and_a_firing_can_outlast_the_log() {
    // 10,000 requests over five minutes. 144 failures is exactly 1.44 %:
    // the rule says `>`, so it stays quiet. 145 fires and is still firing
    // when the log ends.
    let at = |bad: i64| traffic(5, 2000, move |m| if m == 0 { bad } else { 0 });
    let quiet = run_replay(&[availability()], &at(144));
    assert!(quiet.slos[0].alerts[0].firings.is_empty());
    let loud = run_replay(&[availability()], &at(145));
    let firing = &loud.slos[0].alerts[0].firings[0];
    assert_eq!(firing.start, minute(5));
    assert_eq!(firing.end, None);
    assert!(firing.partial_window);
}

#[test]
fn a_latency_slo_counts_slow_requests_and_leaves_5xx_out() {
    let latency = slo("fast", 99.0, SliKind::Latency, Some(250));
    let mut lines = Vec::new();
    for m in 0..10 {
        for n in 0..100 {
            let ms = if m >= 5 && n < 60 { 300.0 } else { 20.0 };
            lines.push(json(m, n % 60, 200, ms));
        }
        lines.push(json(m, 0, 503, 9000.0));
    }
    let replay = run_replay(&[latency], &lines);
    let fast = &replay.slos[0];
    assert_eq!((fast.events, fast.bad), (1000, 300));
    // 99 % leaves a 1 % budget: 14.4x is 14.4 % slow over both windows.
    // At minute 5 the long window is 60 of 600; at minute 6, 120 of 700.
    let firing = &fast.alerts[0].firings[0];
    assert_eq!(firing.start, minute(7));
    assert_eq!(firing.end, None);
}

#[test]
fn line_order_does_not_change_the_replay() {
    let mut lines = incident();
    let sorted = run_replay(&[availability()], &lines);
    lines.reverse();
    assert_eq!(run_replay(&[availability()], &lines), sorted);
}

#[test]
fn requests_without_a_timestamp_are_counted_and_left_out() {
    let mut lines = traffic(10, 1, |_| 0);
    lines.push(
        r#"{"fields":{"message":"request served","route":"/api","status":500,"duration_ms":1}}"#
            .to_owned(),
    );
    lines.push("not a request".to_owned());
    lines.push(
        "2026-12-13T09:00:00Z  INFO request served route=/a status=500 duration_ms=2".to_owned(),
    );
    let replay = run_replay(&[availability()], &lines);
    assert_eq!(replay.requests, 11);
    assert_eq!(replay.untimed, 1);
    assert_eq!(replay.skipped, 1);
    assert_eq!(
        replay.slos[0].bad, 1,
        "the text line counts, the untimed one does not"
    );
}

#[test]
fn a_log_longer_than_the_cap_is_refused() {
    let lines = [json(0, 0, 200, 1.0), json(MAX_SPAN_MINUTES, 0, 200, 1.0)];
    let err = replay(&[availability()], lines.join("\n").as_bytes()).unwrap_err();
    assert!(matches!(err, ReplayError::TooLong { minutes } if minutes == MAX_SPAN_MINUTES + 1));
    assert!(err.to_string().contains("wrong clock"));
    let lines = [
        json(0, 0, 200, 1.0),
        json(MAX_SPAN_MINUTES - 1, 0, 200, 1.0),
    ];
    assert!(replay(&[availability()], lines.join("\n").as_bytes()).is_ok());
}

#[test]
fn an_empty_log_replays_nothing() {
    let replay = run_replay(&[availability()], &[]);
    assert_eq!(replay.span, None);
    assert!(replay.slos[0].alerts.iter().all(|a| !a.evaluated));
    assert!(!replay.paged());
}

#[test]
fn the_report_names_each_firing() {
    let replay = run_replay(&[availability()], &incident());
    let text = render(&replay, "incident.log");
    assert!(
        text.contains("SLO alert replay: incident.log (7200 request(s), 2026-12-13 09:00Z to 2026-12-13 11:00Z, 2h0m)"),
        "{text}"
    );
    assert!(
        text.contains("api  availability (all routes), objective 99.9%, 7200 event(s), 300 bad"),
        "{text}"
    );
    assert!(
        text.contains("page    14.4x 1h/5m   FIRED 2026-12-13 10:12Z, resolved 2026-12-13 10:25Z (13m), peak 83.3x\n"),
        "{text}"
    );
    assert!(
        text.contains("peak 62.5x (log shorter than 6h then)"),
        "{text}"
    );
    assert!(
        text.contains("ticket     1x 3d/6h   not evaluated: the log is shorter than 6h"),
        "{text}"
    );
    assert!(text.contains("A page alert would have fired."), "{text}");

    let quiet = render(
        &run_replay(&[availability()], &traffic(120, 1, |_| 0)),
        "ok.log",
    );
    assert!(quiet.contains("14.4x 1h/5m   quiet"), "{quiet}");
    assert!(quiet.contains("No page alert would have fired."), "{quiet}");
}

#[test]
fn the_report_says_what_was_left_out_and_when_a_firing_did_not_end() {
    let mut lines = traffic(5, 2000, |m| if m == 0 { 145 } else { 0 });
    lines.push(
        r#"{"fields":{"message":"request served","route":"/","status":200,"duration_ms":1}}"#
            .to_owned(),
    );
    lines.push("noise".to_owned());
    let text = render(&run_replay(&[availability()], &lines), "-");
    assert!(
        text.contains("(1 request(s) without a timestamp left out)"),
        "{text}"
    );
    assert!(text.contains("(1 non-request line(s) skipped)"), "{text}");
    assert!(
        text.contains("still firing at the end of the log"),
        "{text}"
    );
}

#[test]
fn durations_and_clocks_read_naturally() {
    assert_eq!(duration(23), "23m");
    assert_eq!(duration(372), "6h12m");
    assert_eq!(duration(3 * 1440 + 125), "3d2h");
    assert_eq!(clock(T0 / 60), "2026-12-13 09:00Z");
    assert_eq!(clock(i64::MAX), i64::MAX.to_string());
}

#[test]
fn run_with_exits_by_whether_a_page_would_have_fired() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, lines: &[String]| {
        let path = dir.path().join(name);
        std::fs::write(&path, lines.join("\n")).unwrap();
        path
    };
    let slos = [availability()];
    assert_eq!(
        run_with(&slos, &write("incident.log", &incident())),
        EXIT_PAGED
    );
    assert_eq!(run_with(&slos, &write("ok.log", &traffic(30, 2, |_| 0))), 0);
    assert_eq!(
        run_with(&slos, &write("empty.log", &["noise".to_owned()])),
        1
    );
    let too_long = [json(0, 0, 200, 1.0), json(MAX_SPAN_MINUTES, 0, 200, 1.0)];
    assert_eq!(run_with(&slos, &write("long.log", &too_long)), 1);
    assert_eq!(run_with(&slos, &dir.path().join("missing.log")), 1);
    assert_eq!(run_with(&[], &write("any.log", &incident())), 1);
}
