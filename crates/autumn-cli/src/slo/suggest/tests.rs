use super::*;
use crate::slo::check::{Outcome, grade};
use proptest::prelude::*;

fn line(route: &str, status: u16, ms: f64) -> String {
    serde_json::json!({
        "level": "INFO",
        "fields": {
            "message": "request served",
            "method": "GET",
            "route": route,
            "status": status,
            "duration_ms": ms,
        },
    })
    .to_string()
}

fn lines(count: usize, route: &str, status: u16, ms: f64) -> Vec<String> {
    vec![line(route, status, ms); count]
}

fn from_log(declared: &[Slo], routes: usize, log: &[String]) -> Suggestions {
    suggest(declared, routes, log.join("\n").as_bytes()).expect("in-memory read")
}

/// The `[[slo]]` tables of a report, read back the way `autumn.toml` is.
fn parse(report: &str) -> Vec<Slo> {
    #[derive(serde::Deserialize)]
    struct Root {
        #[serde(default)]
        slo: Vec<SloConfig>,
    }
    let root: Root = toml::from_str(report).unwrap_or_else(|e| panic!("{e}\n{report}"));
    validate(&root.slo).unwrap_or_else(|e| panic!("{e}\n{report}"))
}

fn slos(suggestions: &Suggestions) -> Vec<Slo> {
    suggestions.grades.iter().map(|g| g.slo.clone()).collect()
}

fn find<'a>(suggestions: &'a Suggestions, name: &str) -> &'a Slo {
    &suggestions
        .grades
        .iter()
        .find(|g| g.slo.name == name)
        .unwrap_or_else(|| panic!("no {name} in {suggestions:?}"))
        .slo
}

#[test]
fn suggests_the_tightest_objectives_the_log_supports() {
    // 20 000 requests, 8 failures: 99.9 % allows 20, and half of that is 10.
    let mut log = lines(18_992, "/orders", 200, 40.0);
    log.extend(lines(1_000, "/search", 200, 300.0));
    log.extend(lines(8, "/orders", 503, 1.0));
    let found = from_log(&[], 3, &log);
    assert_eq!(found.requests, 20_000);
    assert_eq!(find(&found, "availability").objective_ppm, 999_000);
    // 5 % of all requests take 300 ms, so the 99 % bound is 500 ms.
    let all = find(&found, "latency");
    assert_eq!(all.objective_ppm, 990_000);
    assert_eq!(
        all.sli,
        Sli::Latency {
            route: None,
            threshold_ms: 500
        }
    );
    assert_eq!(
        find(&found, "orders-latency").sli,
        Sli::Latency {
            route: Some("/orders".to_owned()),
            threshold_ms: 100
        }
    );
    assert_eq!(
        find(&found, "search-latency").sli,
        Sli::Latency {
            route: Some("/search".to_owned()),
            threshold_ms: 500
        }
    );
}

#[test]
fn a_clean_log_supports_only_the_objective_its_size_can_show() {
    for (requests, objective) in [
        (200, 950_000),
        (999, 980_000),
        (1_000, 990_000),
        (9_999, 995_000),
        (10_000, 999_000),
        (100_000, 999_900),
    ] {
        let found = from_log(&[], 0, &lines(requests, "/a", 200, 1.0));
        assert_eq!(
            find(&found, "availability").objective_ppm,
            objective,
            "{requests} requests"
        );
    }
}

#[test]
fn a_short_log_gets_a_note_and_no_objective() {
    let found = from_log(&[], 3, &lines(199, "/a", 200, 1.0));
    assert_eq!(found.grades, []);
    assert_eq!(found.notes.len(), 3, "{:?}", found.notes);
    assert!(found.notes[0].contains("200"), "{:?}", found.notes);
}

#[test]
fn traffic_too_bad_for_every_objective_gets_a_note() {
    let mut log = lines(900, "/a", 200, 20_000.0);
    log.extend(lines(100, "/a", 500, 1.0));
    let found = from_log(&[], 0, &log);
    assert_eq!(found.grades, []);
    assert!(found.notes[0].contains("95%"), "{:?}", found.notes);
    assert!(found.notes[1].contains("10000 ms"), "{:?}", found.notes);
}

#[test]
fn latency_falls_back_to_a_looser_objective_before_it_gives_up() {
    // 2 % never finish in time: no bound holds 99 %, and 1 s holds 95 %.
    let mut log = lines(980, "/a", 200, 700.0);
    log.extend(lines(20, "/a", 200, 30_000.0));
    let found = from_log(&[], 0, &log);
    let latency = find(&found, "latency");
    assert_eq!(latency.objective_ppm, 950_000);
    assert_eq!(
        latency.sli,
        Sli::Latency {
            route: None,
            threshold_ms: 1_000
        }
    );
}

#[test]
fn only_the_busiest_matched_routes_get_their_own_slo() {
    let mut log = lines(5_000, "_unmatched", 404, 9_000.0);
    log.extend(lines(400, "/a", 200, 1.0));
    log.extend(lines(300, "/b/{id}", 200, 1.0));
    log.extend(lines(200, "/c", 200, 1.0));
    let names = |routes| {
        slos(&from_log(&[], routes, &log))
            .into_iter()
            .map(|slo| slo.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names(0), ["availability", "latency"]);
    assert_eq!(
        names(2),
        ["availability", "latency", "a-latency", "b-id-latency"]
    );
    assert_eq!(names(9).len(), 5);
}

#[test]
fn an_sli_that_is_already_declared_is_left_out_and_its_name_stays_taken() {
    let log = lines(1_000, "/a", 200, 1.0);
    let declared = parse(
        "[[slo]]\nname = \"uptime\"\nobjective = 99\nsli = \"availability\"\n\
         [[slo]]\nname = \"a-latency\"\nobjective = 99\nsli = \"latency\"\n\
         route = \"/other\"\nthreshold_ms = 5\n",
    );
    let found = from_log(&declared, 1, &log);
    let names: Vec<_> = slos(&found).into_iter().map(|slo| slo.name).collect();
    assert_eq!(names, ["latency", "a-latency-2"]);
    assert!(found.notes[0].contains("uptime"), "{:?}", found.notes);
}

#[test]
fn names_are_valid_for_every_route() {
    let deep = format!("/{}", "a-very-long-segment/".repeat(5));
    let mut log = Vec::new();
    let routes = ["/", "/2024/{year}", "/{id}", "/a/b", "/a-b", deep.as_str()];
    for route in routes {
        log.extend(lines(200, route, 200, 1.0));
    }
    let found = from_log(&[], 9, &log);
    assert_eq!(found.notes, Vec::<String>::new());
    assert_eq!(parse(&render(&found)), slos(&found));
    let names: BTreeSet<_> = slos(&found).into_iter().map(|slo| slo.name).collect();
    assert_eq!(names.len(), routes.len() + 2);
    for name in ["root-latency", "a-b-latency", "a-b-latency-2"] {
        assert!(names.contains(name), "{names:?}");
    }
}

#[test]
fn a_route_no_slo_can_hold_cannot_leave_its_comment() {
    let mut log = lines(300, "/a\nevil = 1", 200, 1.0);
    log.extend(lines(200, "/b", 200, 1.0));
    let found = from_log(&[], 2, &log);
    assert_eq!(found.notes.len(), 1, "{:?}", found.notes);
    let report = render(&found);
    assert!(
        report
            .lines()
            .all(|l| !l.starts_with("evil") && !l.contains("route = \"/a")),
        "{report}"
    );
    assert_eq!(parse(&report), slos(&found));
}

#[test]
fn the_report_says_what_each_suggestion_rests_on() {
    let mut log = lines(996, "/a", 200, 4.0);
    log.extend(lines(4, "/a", 200, 180.0));
    log.push("not a request".to_owned());
    let report = render(&from_log(&[], 1, &log));
    for expected in [
        "from 1000 request(s)",
        "1 line(s) without a route, a status and a latency",
        "# 1000 request(s), 0 failed (5xx): 0% of the error budget.",
        "# 1000 request(s), 4 over 100 ms: 40% of the error budget.",
        "[[slo]]\nname = \"a-latency\"\nobjective = 99\nsli = \"latency\"\n\
         route = \"/a\"\nthreshold_ms = 100\n",
    ] {
        assert!(report.contains(expected), "{expected:?} not in\n{report}");
    }
}

#[test]
fn run_exits_zero_with_a_report_and_one_on_bad_input() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("access.log");
    std::fs::write(&log, lines(200, "/a", 200, 1.0).join("\n")).expect("write log");
    assert_eq!(run_with(&[], &log, 3), 0);
    assert_eq!(run_with(&[], &dir.path().join("missing.log"), 3), 1);
    std::fs::write(&log, "12.5\n").expect("write log");
    assert_eq!(run_with(&[], &log, 3), 1);
}

/// `autumn slo check` on `log` with the one SLO `slo`.
fn graded(slo: &Slo, log: &[String]) -> Grade {
    grade(std::slice::from_ref(slo), log.join("\n").as_bytes())
        .expect("in-memory read")
        .grades
        .remove(0)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// The report reads back as the suggested SLOs, `autumn slo check` counts
    /// the same events for each, and each has headroom at its own threshold
    /// and none at the next tighter one.
    #[test]
    fn slo_check_agrees_with_every_suggestion(
        groups in prop::collection::vec(
            (0usize..4, prop::sample::select(vec![200u16, 404, 500, 503]),
             0.1f64..12_000.0, 1usize..600),
            1..12,
        ),
        routes in 0usize..5,
    ) {
        let paths = ["/a", "/b/{id}", "/", "_unmatched"];
        let log: Vec<String> = groups
            .iter()
            .flat_map(|&(path, status, ms, count)| lines(count, paths[path], status, ms))
            .collect();
        let found = from_log(&[], routes, &log);
        prop_assert_eq!(parse(&render(&found)), slos(&found));
        for suggested in &found.grades {
            let checked = graded(&suggested.slo, &log);
            prop_assert_eq!(&checked, suggested);
            prop_assert_eq!(checked.outcome(), Outcome::Met);
            prop_assert!(checked.budget_spent() <= 0.5 + 1e-9);
            if let Sli::Latency { route, threshold_ms } = &suggested.slo.sli {
                prop_assert!(*threshold_ms >= MIN_THRESHOLD_MS);
                let tighter = LATENCY_BUCKETS_MS
                    .iter()
                    .rev()
                    .find(|b| *b < threshold_ms && **b >= MIN_THRESHOLD_MS);
                if let Some(&threshold_ms) = tighter {
                    let slo = Slo {
                        sli: Sli::Latency { route: route.clone(), threshold_ms },
                        ..suggested.slo.clone()
                    };
                    prop_assert!(graded(&slo, &log).budget_spent() > 0.5);
                }
            }
        }
    }
}
