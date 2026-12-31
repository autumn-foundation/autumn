use super::*;
use autumn_web::graph::manifest::build;
use autumn_web::graph::{JobGraphDescriptor, JobKind};

const NEW_YORK: &str = "America/New_York";

fn ts(text: &str) -> Timestamp {
    text.parse().expect("timestamp")
}

fn task(name: &str, schedule: &str) -> Task {
    Task {
        name: name.to_owned(),
        schedule: Schedule::parse(schedule),
    }
}

fn report(tasks: &[(&str, &str)], from: &str, days: u16) -> (String, bool) {
    let tasks: Vec<Task> = tasks.iter().map(|(n, s)| task(n, s)).collect();
    let forecast = Forecast::new(&tasks, ts(from), days);
    (forecast.render(), forecast.has_broken_task())
}

/// The effects of the clock changes of 2027 on one schedule.
fn effects(expression: &str, zone: &str) -> Vec<String> {
    let tasks = [task("t", &format!("{expression} ({zone})"))];
    Forecast::new(&tasks, ts("2027-01-01T00:00:00Z"), 1)
        .clock_changes
        .into_iter()
        .flat_map(|change| {
            let date = change.date;
            change
                .effects
                .into_iter()
                .map(move |effect| format!("{date} {effect}"))
        })
        .collect()
}

#[test]
fn the_graph_text_reads_back_as_the_declaration() {
    assert_eq!(Schedule::parse("1h 30m"), Schedule::Every("1h 30m".into()));
    let cron = |expression: &str, zone: Option<&str>| Schedule::Cron {
        expression: expression.into(),
        zone: zone.map(Into::into),
    };
    assert_eq!(
        Schedule::parse("0 0 3 * * * (America/New_York)"),
        cron("0 0 3 * * *", Some(NEW_YORK))
    );
    assert_eq!(Schedule::parse("0 0 3 * * *"), cron("0 0 3 * * *", None));
}

#[test]
fn only_scheduled_tasks_are_read_from_the_graph() {
    const TASK: JobGraphDescriptor = JobGraphDescriptor {
        name: "nightly",
        kind: JobKind::Scheduled,
        handler: "nightly",
        module_path: "app::tasks",
        schedule: "0 0 3 * * *",
        mutating: false,
        mutating_symbols: &[],
        file: "src/tasks.rs",
        line: 1,
        crate_version: "0.1.0",
        signature_symbols: &[],
        signature_bindings: &[],
        dot_mutation_receivers: &[],
        body_symbols: &[],
        sql_symbols: &[],
    };
    const JOB: JobGraphDescriptor = JobGraphDescriptor {
        name: "mail",
        kind: JobKind::Job,
        handler: "mail",
        schedule: "",
        ..TASK
    };
    const EMPTY: JobGraphDescriptor = JobGraphDescriptor {
        name: "empty",
        handler: "empty",
        schedule: "",
        ..TASK
    };
    let graph = build(&[], 0, &[], &[], &[], &[TASK, JOB, EMPTY]);
    let mut tasks = declared_tasks(&graph);
    tasks.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(tasks, [task("empty", ""), task("nightly", "0 0 3 * * *")]);
}

#[test]
fn each_task_shows_its_next_run_in_its_own_zone() {
    let (report, broken) = report(
        &[
            ("nightly", "0 0 3 * * * (America/New_York)"),
            ("poll", "5m"),
            ("tick", "* * * * * *"),
        ],
        "2026-12-30T12:00:00Z",
        7,
    );
    assert!(!broken);
    let lines: Vec<&str> = report.lines().map(str::trim_end).collect();
    assert_eq!(
        lines,
        [
            "3 scheduled tasks, 2026-12-30 12:00 UTC to 2027-01-06 12:00 UTC",
            "",
            "  Task     Schedule                        Next run                   Runs",
            "  nightly  0 0 3 * * * (America/New_York)  2026-12-31 03:00 EST       7",
            "  poll     every 5m                        timer starts with the app  -",
            "  tick     * * * * * *                     2026-12-30 12:00:01 UTC    over 50000",
        ]
    );
}

#[test]
fn the_end_of_time_is_not_a_panic() {
    let from = Timestamp::MAX.to_string();
    for schedule in [
        "0 0 3 * * *",
        "0 0 3 * * * (Asia/Tokyo)",
        "0 0,30 2 * * * (America/New_York)",
    ] {
        let (report, _) = report(&[("t", schedule)], &from, 31);
        assert!(report.starts_with("1 scheduled task, 9999-12-"), "{report}");
    }
}

#[test]
fn an_app_without_tasks_says_so() {
    let (report, broken) = report(&[], "2026-12-30T12:00:00Z", 7);
    assert_eq!(report, "This app declares no #[scheduled] task.\n");
    assert!(!broken);
}

#[test]
fn a_task_that_never_runs_is_a_failure() {
    for (schedule, reason) in [
        ("0 0 25 * * *", "never runs: "),
        ("every night", "never runs: "),
        ("", "never runs: "),
        ("5m (UTC)", "never runs: "),
        ("0 0 3 * * * (UTC) (UTC)", "never runs: "),
        ("0 0 0 30 2 *", "never runs: no date matches the expression"),
        ("0 0 25 * * * (Mars/Base)", "never runs: "),
    ] {
        let (report, broken) = report(&[("t", schedule)], "2026-12-30T12:00:00Z", 7);
        assert!(broken, "{schedule}: {report}");
        assert!(report.contains(reason), "{schedule}: {report}");
    }
}

#[test]
fn an_unknown_zone_is_a_failure_and_the_runs_are_in_utc() {
    let (report, broken) = report(
        &[("digest", "0 0 9 * * * (US/Easten)")],
        "2026-12-30T12:00:00Z",
        7,
    );
    assert!(broken);
    assert!(report.contains("2026-12-31 09:00 UTC"), "{report}");
    assert!(
        report.contains("digest runs in UTC: the time zone `US/Easten` is unknown"),
        "{report}"
    );
}

#[test]
fn a_star_in_the_seconds_field_is_a_burst() {
    let (text, broken) = report(&[("t", "* 0 3 * * *")], "2026-12-30T03:00:30Z", 7);
    assert!(!broken);
    assert!(text.contains("runs 60 times in a row"), "{text}");
    for fine in ["* * * * * *", "0 * * * * *", "*/2 0 3 * * *", "0 3 * * *"] {
        let (text, _) = report(&[("t", fine)], "2026-12-30T03:00:30Z", 1);
        assert!(!text.contains("in a row"), "{fine}: {text}");
    }
}

#[test]
fn one_time_in_the_missing_hour_moves_and_a_list_of_times_is_skipped() {
    assert_eq!(
        effects("0 30 2 * * *", NEW_YORK),
        ["2027-03-14 t moves its 02:30 run to 03:00"]
    );
    assert_eq!(
        effects("0 0,30 2 * * *", NEW_YORK),
        ["2027-03-14 t skips its 02:00, 02:30 runs"]
    );
}

#[test]
fn one_time_in_the_repeated_hour_runs_once_and_a_list_of_times_repeats() {
    assert_eq!(effects("0 30 1 * * *", NEW_YORK), [""; 0]);
    assert_eq!(
        effects("0 0,30 1 * * *", NEW_YORK),
        ["2027-11-07 t repeats its 01:00, 01:30 runs"]
    );
    assert_eq!(
        effects("0 */10 1 * * *", NEW_YORK),
        ["2027-11-07 t repeats 6 runs from 01:00"]
    );
}

#[test]
fn a_task_that_keeps_its_pace_has_no_clock_change() {
    for (expression, zone) in [
        ("0 0 * * * *", NEW_YORK),
        ("0 */5 * * * *", NEW_YORK),
        ("0 0 9 * * *", NEW_YORK),
        ("0 30 2 * * *", "Asia/Tokyo"),
        ("0 0,30 2 1 6 *", NEW_YORK),
    ] {
        assert_eq!(effects(expression, zone), [""; 0], "{expression} {zone}");
    }
}

#[test]
fn a_half_hour_clock_change_is_read_as_half_an_hour() {
    // Lord Howe Island moves its clock by 30 minutes: 02:00 to 02:30 does not
    // happen on 2027-10-03.
    let tasks = [task("t", "0 15 2 * * * (Australia/Lord_Howe)")];
    let forecast = Forecast::new(&tasks, ts("2027-06-01T00:00:00Z"), 1);
    let text = forecast.render();
    assert!(
        text.contains("2027-10-03 Australia/Lord_Howe: 02:00 to 02:30 does not happen"),
        "{text}"
    );
    assert!(text.contains("t moves its 02:15 run to 02:30"), "{text}");
}

#[test]
fn tasks_that_start_together_are_grouped() {
    let (report, _) = report(
        &[
            ("a", "0 0 0 * * *"),
            ("b", "0 0 0 * * *"),
            ("c", "0 0 19 * * * (America/New_York)"),
            ("d", "0 30 0 * * *"),
        ],
        "2026-12-30T12:00:00Z",
        7,
    );
    assert!(
        report.contains("  3 tasks, 7 times (first 2026-12-31 00:00 UTC): a, b, c\n"),
        "{report}"
    );
    assert!(!report.contains(", d"), "{report}");
}

#[test]
fn run_reads_a_committed_graph() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("graph.json");
    let graph = build(&[], 0, &[], &[], &[], &[]);
    std::fs::write(&path, graph.to_json()).expect("write");
    let options = |graph| ForecastOptions {
        graph: Some(graph),
        build: BuildTarget {
            package: None,
            bin: None,
            features: crate::routes::CargoFeatures::default(),
            release: false,
        },
        from: None,
        days: 7,
    };
    assert!(run(&options(path.to_str().expect("utf-8"))).is_ok());
    let missing = dir.path().join("none.json");
    let exit = run(&options(missing.to_str().expect("utf-8"))).expect_err("no file");
    assert_eq!(exit.code(), 1);
}
