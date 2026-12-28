use super::*;
use autumn_web::slo::{SliKind, SloConfig, validate};

/// 2026-12-13, a Sunday, at 00:00 UTC.
const SUNDAY: i64 = 1_797_120_000 / 60;

/// A log line for a request `minute` minutes after [`SUNDAY`].
fn line(minute: i64, method: &str, route: &str) -> String {
    let at = jiff::Timestamp::from_second((SUNDAY + minute) * 60 + 30).unwrap();
    format!(
        r#"{{"timestamp":"{at}","fields":{{"method":"{method}","route":"{route}","status":200,"duration_ms":3.0}}}}"#
    )
}

fn repeat(log: &mut Vec<String>, times: usize, minute: i64, method: &str) {
    log.extend(std::iter::repeat_n(line(minute, method, "/a"), times));
}

/// `days` days with `per_minute(minute)` GETs in each minute.
fn traffic(days: i64, per_minute: impl Fn(i64) -> usize) -> Vec<String> {
    let mut log = Vec::new();
    for minute in 0..days * DAY {
        repeat(&mut log, per_minute(minute), minute, "GET");
    }
    log
}

fn request(route: &str, status: u16) -> Request {
    Request {
        route: route.to_owned(),
        status,
        ms: 1.0,
    }
}

fn gate(readonly: bool) -> Gate {
    Gate::new(&AutumnConfig::default(), readonly)
}

fn slos(tables: &[(&str, f64, Option<&str>)]) -> Vec<Slo> {
    let configs: Vec<SloConfig> = tables
        .iter()
        .map(|&(name, objective, route)| SloConfig {
            name: name.to_owned(),
            objective,
            sli: SliKind::Availability,
            route: route.map(str::to_owned),
            threshold_ms: None,
            description: None,
        })
        .collect();
    validate(&configs).unwrap()
}

fn planned(log: &[String], window: i64, top: usize) -> Plan {
    plan(&gate(false), &[], window, top, log.join("\n").as_bytes()).unwrap()
}

/// The start of each of the best windows, as the report prints it.
fn labels(plan: &Plan) -> Vec<String> {
    plan.best.iter().map(|c| label(c.start, plan)).collect()
}

#[test]
fn the_quietest_time_of_day_wins() {
    // One request a minute from 03:00 to 03:30, three in the rest of the day.
    let log = traffic(2, |m| {
        if (180..210).contains(&(m % DAY)) {
            1
        } else {
            3
        }
    });
    let plan = planned(&log, 20, 1);
    assert_eq!(plan.period, DAY);
    // 03:05 and 03:10 are as quiet, but a window there runs over into more.
    assert_eq!(labels(&plan), ["03:00 to 03:20"]);
    let best = &plan.best[0];
    assert_eq!(
        (best.seen, best.most, best.total, best.overrun),
        (2, 20, 40, Some(40))
    );
    assert_eq!(plan.busiest.most, 60);
}

#[test]
fn two_weeks_tell_the_days_of_the_week_apart() {
    // Quiet on Wednesdays from 02:00 to 02:30 only.
    let wednesday = 3 * DAY + 120;
    let log = traffic(14, |m| {
        usize::from(!(wednesday..wednesday + 30).contains(&(m % WEEK)))
    });
    let weekly = planned(&log, 30, 1);
    assert_eq!(weekly.period, WEEK);
    assert_eq!(labels(&weekly), ["Wed 02:00 to 02:30"]);
    assert_eq!((weekly.best[0].seen, weekly.best[0].most), (2, 0));

    // A quiet last hour does not cost a two-week log its weekdays.
    assert_eq!(planned(&log[..log.len() - 60], 30, 1).period, WEEK);
    // A shorter log: the busy nights at 02:00 count against it.
    let daily = planned(&log[..log.len() - 61], 30, 1);
    assert_eq!(daily.period, DAY);
    assert_eq!(daily.best[0].most, 30);
}

#[test]
fn a_time_is_judged_by_its_busiest_window_not_its_average() {
    // 01:00 is silent on two nights, as in an outage or a lost log, and busy
    // on the third. 05:00 has a little traffic every night.
    let log = traffic(3, |m| match (m % DAY, m / DAY) {
        (60..70, 0 | 1) => 0,
        (60..70, _) => 9,
        (300..310, _) => 4,
        _ => 10,
    });
    let plan = planned(&log, 10, 1);
    assert_eq!(labels(&plan), ["05:00 to 05:10"]);
    assert_eq!(plan.best[0].most, 40);
}

#[test]
fn a_tie_goes_to_the_time_with_room_to_run_over() {
    // Both are silent for 10 minutes. After 02:10 it is busy, after 04:10 not.
    let log = traffic(1, |m| match m {
        120..130 | 240..250 => 0,
        250..260 => 1,
        _ => 5,
    });
    let plan = planned(&log, 10, 2);
    assert_eq!(labels(&plan), ["04:00 to 04:10", "02:00 to 02:10"]);
    assert_eq!(
        (plan.best[0].overrun, plan.best[1].overrun),
        (Some(10), Some(50))
    );
}

#[test]
fn an_overrun_past_the_end_of_the_log_is_unknown_not_quiet() {
    // One request a minute all day: 23:40 has no known overrun, so it does
    // not beat the other times.
    let plan = planned(&traffic(1, |_| 1), 20, 1);
    assert_eq!(labels(&plan), ["00:00 to 00:20"]);
    assert_eq!(plan.best[0].overrun, Some(20));

    // With the least traffic it still wins, and the report says so.
    let plan = planned(&traffic(1, |m| 1 + usize::from(m < DAY - 20)), 20, 1);
    assert_eq!(labels(&plan), ["23:40 to 00:00"]);
    assert_eq!(plan.best[0].overrun, None);
    let report = render(&plan, &gate(false), "a.log");
    assert!(
        report.contains("; the log does not show the next 20m\n"),
        "{report}"
    );
}

#[test]
fn the_windows_do_not_overlap_even_across_midnight() {
    let log = traffic(3, |m| usize::from((30..DAY - 30).contains(&(m % DAY))));
    let plan = planned(&log, 60, 5);
    assert_eq!(labels(&plan)[0], "23:30 to 00:30");
    assert_eq!(plan.best.len(), 5);
    for (i, a) in plan.best.iter().enumerate() {
        for b in &plan.best[..i] {
            let apart = (a.start - b.start).rem_euclid(DAY);
            assert!(apart >= 60 && DAY - apart >= 60, "{a:?} {b:?}");
        }
    }
}

#[test]
fn the_gate_lets_through_what_maintenance_mode_lets_through() {
    let refused = |readonly, method, route| gate(readonly).refuses(method, &request(route, 200));
    for route in [
        "/health",
        "/live",
        "/ready",
        "/startup",
        "/actuator",
        "/actuator/health",
    ] {
        assert!(!refused(false, Some("GET"), route), "{route}");
    }
    for route in ["/", "/healthz", "/actuators", "/a", check::UNMATCHED] {
        assert!(refused(false, Some("GET"), route), "{route}");
        assert!(!refused(true, Some("GET"), route), "{route}");
        assert!(refused(true, Some("POST"), route), "{route}");
    }
    for method in ["HEAD", "OPTIONS", "CONNECT"] {
        assert!(!refused(true, Some(method), "/a"), "{method}");
    }
    assert!(refused(true, None, "/a"));
    // A CONNECT that opened no WebSocket is not one the gate passes.
    for status in [404, 405, 500] {
        assert!(gate(true).refuses(Some("CONNECT"), &request("/a", status)));
    }

    let mut config = AutumnConfig::default();
    config.actuator.prefix = "/ops/".to_owned();
    config.health.path = "/up".to_owned();
    let gate = Gate::new(&config, false);
    assert!(
        !gate.refuses(None, &request("/ops/metrics", 200))
            && !gate.refuses(None, &request("/up", 200))
    );
    assert!(
        gate.refuses(None, &request("/actuator", 200))
            && gate.refuses(None, &request("/health", 200))
    );
    config.actuator.prefix = "/".to_owned();
    let gate = Gate::new(&config, false);
    assert!(!gate.refuses(None, &request("/", 200)) && gate.refuses(None, &request("/a", 200)));
}

#[test]
fn readonly_plans_around_writes_only() {
    let mut log = traffic(1, |m| if (60..120).contains(&m) { 0 } else { 5 });
    // Every write but one hour's comes while reads are quiet.
    for minute in (0..DAY).filter(|m| !(600..660).contains(m)) {
        repeat(&mut log, 1, minute, "POST");
    }
    let text = log.join("\n");
    let start = |readonly| {
        let plan = plan(&gate(readonly), &[], 60, 1, text.as_bytes()).unwrap();
        (labels(&plan)[0].clone(), plan.best[0].most)
    };
    assert_eq!(start(false), ("01:00 to 02:00".to_owned(), 60));
    assert_eq!(start(true), ("10:00 to 11:00".to_owned(), 0));
}

#[test]
fn an_availability_slo_shows_the_budget_the_window_spends() {
    // One request a minute: 43,200 in 30 days, so 99.9 % allows 43.2 bad.
    let mut log = traffic(2, |_| 1);
    log.push(line(3, "GET", "/pay"));
    log.push(line(3, "GET", "/actuator/health"));
    let slos = slos(&[
        ("all", 99.9, None),
        ("pay", 99.0, Some("/pay")),
        ("none", 99.0, Some("/x")),
    ]);
    let plan = plan(&gate(false), &slos, 20, 1, log.join("\n").as_bytes()).unwrap();
    assert_eq!(
        plan.slos.iter().map(|s| s.events).collect::<Vec<_>>(),
        [2882, 1, 0]
    );
    // The best window is not the one with the /pay request.
    assert_eq!(plan.best[0].bad, [20, 0, 0]);
    let spent = plan.slos[0].spent(20, plan.span_minutes());
    assert!(
        (spent - 20.0 / (43_200.0 * 2882.0 / 2880.0 * 0.001)).abs() < 1e-9,
        "{spent}"
    );
    // The one /pay request in two days is 15 in 30 days; 1 % of them is 0.15.
    let spent = plan.slos[1].spent(1, plan.span_minutes());
    assert!((spent - 1.0 / 0.15).abs() < 1e-9, "{spent}");
    let report = render(&plan, &gate(false), "a.log");
    assert!(
        report.contains("SLO all: 46.3% of its 30-day error budget"),
        "{report}"
    );
    assert!(report.contains("SLO none: 0.0% of its"), "{report}");
}

#[test]
fn a_latency_slo_has_no_budget_line() {
    let config = SloConfig {
        name: "fast".to_owned(),
        objective: 99.0,
        sli: SliKind::Latency,
        route: None,
        threshold_ms: Some(100),
        description: None,
    };
    let slos = validate(&[config]).unwrap();
    let log = traffic(1, |_| 1).join("\n");
    let plan = plan(&gate(false), &slos, 20, 1, log.as_bytes()).unwrap();
    assert!(plan.slos.is_empty() && plan.best[0].bad.is_empty());
}

#[test]
fn a_window_is_judged_only_where_the_log_covers_all_of_it() {
    // 10:02 to 10:31: the only whole 20-minute windows start at 05 and 10.
    let log: Vec<String> = (602..632).map(|m| line(m, "GET", "/a")).collect();
    let plan = planned(&log, 20, 9);
    assert_eq!(labels(&plan), ["10:05 to 10:25"]);
    assert_eq!(plan.busiest.start, 605);
    let report = render(&plan, &gate(false), "a.log");
    assert!(report.contains("The log covers only 30m."), "{report}");

    let short = plan_error(&log[..20], 20);
    assert!(
        matches!(
            short,
            PlanError::TooShort {
                span: 20,
                window: 20
            }
        ),
        "{short}"
    );
}

fn plan_error(log: &[String], window: i64) -> PlanError {
    plan(&gate(false), &[], window, 1, log.join("\n").as_bytes()).unwrap_err()
}

#[test]
fn a_log_with_no_timed_request_or_a_wrong_clock_is_refused() {
    let untimed = r#"{"fields":{"route":"/a","status":200,"duration_ms":3.0}}"#.to_owned();
    assert!(matches!(plan_error(&[untimed], 5), PlanError::NoRequest));
    let clock = [line(0, "GET", "/a"), line(MAX_SPAN_MINUTES, "GET", "/a")];
    assert!(matches!(plan_error(&clock, 5), PlanError::TooLong { .. }));
}

#[test]
fn the_report_names_the_windows_and_what_it_left_out() {
    let mut log = traffic(14, |m| usize::from(!(DAY..DAY + 60).contains(&(m % WEEK))));
    log.push("# a comment".to_owned());
    log.push("2026-12-13T10:00:00Z  INFO app: started".to_owned());
    log.push("route=/a status=200 duration_ms=3".to_owned());
    let report = render(&planned(&log, 30, 1), &gate(false), "a.log");
    assert_eq!(
        report,
        "\u{1F342} Maintenance plan: a.log (20040 request(s) over 14d)\n   \
         (1 request(s) without a timestamp left out)\n   \
         (1 non-request line(s) skipped)\n\n   \
         The quietest 30m (UTC), by the requests `maintenance on` would refuse:\n\n   \
         Mon 00:00 to 00:30  up to 0 refused, 0.0 on average over 2 window(s); \
         up to 0 more in the next 30m\n   \
         The busiest, to compare: Thu 00:00 to 00:30, up to 30 refused.\n"
    );
    let readonly = render(&planned(&log[..4000], 90, 1), &gate(true), "a.log");
    assert!(
        readonly.contains("The quietest 1h30m (UTC), by the writes `maintenance on --readonly`")
    );
    assert!(
        readonly.contains("shorter than 14d, so the days"),
        "{readonly}"
    );
}

#[test]
fn a_window_is_one_minute_to_twelve_hours() {
    for (text, minutes) in [
        ("20m", 20),
        ("1h30m", 90),
        ("90s", 2),
        ("60s", 1),
        ("12h", 720),
    ] {
        assert_eq!(parse_window(text), Ok(minutes), "{text}");
    }
    for text in [
        "",
        "20",
        "0m",
        "59s",
        "12h1s",
        "1d",
        "-5m",
        "99999999999999999999h",
    ] {
        assert_eq!(parse_window(text), Err(InvalidWindow), "{text}");
    }
}

#[test]
fn the_command_exits_1_when_the_log_gives_no_plan() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("access.log");
    let missing = run_with(&gate(false), &[], &log, 20, 3).unwrap_err();
    assert_eq!(missing.code(), 1);
    assert!(missing.to_string().contains("access.log"), "{missing}");
    std::fs::write(&log, traffic(1, |_| 1).join("\n")).unwrap();
    run(&log, 20, true, 3).unwrap();
}
