use super::*;

/// 2026-12-28 12:00:00 UTC, in milliseconds.
const NOON: i64 = 1_798_459_200_000;

const CONTRACT: &str = r#"
version = 1
[provenance]
autumn_version = "0.12.0"
calibrated_at = "2026-09-01T12:04:11Z"
route_graph_digest = "sha256:0"
[host]
os = "plan9"
arch = "mips"
logical_cpus = 3
[calibration]
profile = "prod"
seed = 1
concurrency = [1]
rung_ms = 1
runs = 1
warmup_ms = 1
[envelope]
sustained_rps = 1.0
p99_latency_ms = 1.0
saturation_concurrency = 6
admission_limit = 12
"#;

/// A log line for a request that starts `start` ms after [`NOON`] and runs
/// for `ms`.
fn line(start: i64, ms: i64, route: &str) -> String {
    let at = jiff::Timestamp::from_millisecond(NOON + start + ms).unwrap();
    format!(
        r#"{{"timestamp":"{at}","fields":{{"method":"GET","route":"{route}","status":200,"duration_ms":{ms}.0}}}}"#
    )
}

fn log(requests: &[(i64, i64)]) -> String {
    let lines: Vec<String> = requests
        .iter()
        .map(|&(at, ms)| line(at, ms, "/a"))
        .collect();
    lines.join("\n")
}

fn traffic(log: &str) -> Traffic {
    let gate = Gate::new(&AutumnConfig::default(), false);
    read(&gate, log.as_bytes()).unwrap()
}

fn config(toml: &str) -> AutumnConfig {
    toml::from_str(toml).unwrap()
}

fn prod(toml: &str) -> AutumnConfig {
    let mut config = config(toml);
    config.profile = Some("prod".to_owned());
    config
}

fn limit(places: usize) -> Ceiling {
    Ceiling::new(&AutumnConfig::default(), Some(places)).unwrap()
}

/// The offsets from [`NOON`], in ms, of the requests `places` refuses.
fn refused_at(traffic: &Traffic, places: usize) -> Vec<i64> {
    refused(&traffic.served, places)
        .iter()
        .map(|request| request.start / 1000 - NOON)
        .collect()
}

#[test]
fn a_request_runs_from_its_duration_before_its_line_to_its_line() {
    // The lines come in the order the requests end, not start.
    let traffic = traffic(&log(&[(10, 5), (0, 100), (99, 10), (109, 1)]));
    let starts: Vec<i64> = traffic
        .served
        .iter()
        .map(|r| r.start / 1000 - NOON)
        .collect();
    assert_eq!(starts, [0, 10, 99, 109]);
    // 99 joins the one from 0. 109 starts as 99 ends, so they do not overlap.
    let in_flight = in_flight(&traffic.served);
    assert_eq!(in_flight.peak, 2);
    assert_eq!(in_flight.peak_at, (NOON + 10) * 1000);
}

#[test]
fn a_refused_request_takes_no_place() {
    // Two places. The third and fourth find both taken. The fifth starts when
    // the first two are done; only a refused request that kept its place
    // would still block it.
    let traffic = traffic(&log(&[(0, 100), (1, 99), (2, 500), (3, 500), (100, 10)]));
    assert_eq!(refused_at(&traffic, 2), [2, 3]);
    assert_eq!(refused_at(&traffic, 3), [3]);
    assert_eq!(refused_at(&traffic, 4), [0i64; 0]);
}

/// [`line`], with the `request_id` a server gives every request but the
/// outer line of an MCP call.
fn with_id(start: i64, ms: i64, route: &str) -> String {
    line(start, ms, route).replacen(r#""method""#, r#""request_id":"r","method""#, 1)
}

/// The outer line of an MCP call.
fn mcp(start: i64, ms: i64) -> String {
    line(start, ms, "/mcp").replacen("GET", "POST", 1)
}

#[test]
fn a_tool_call_counts_once() {
    // Two tool calls and a page. The second call ends first.
    let lines = [
        with_id(2, 40, "/orders"),
        mcp(1, 42),
        with_id(1, 60, "/orders"),
        mcp(0, 62),
        with_id(3, 70, "/"),
    ];
    let traffic = traffic(&lines.join("\n"));
    assert_eq!(traffic.tool_calls, 2);
    assert_eq!(in_flight(&traffic.served).peak, 3);
    let (report, _) = render(&traffic, &limit(3), "app.log");
    assert!(
        report.contains("(2 MCP tool call(s) logged twice, paired by time and counted once)"),
        "{report}"
    );
}

#[test]
fn a_tool_call_holds_its_place_as_long_as_the_outer_request_runs() {
    // The answer of the tool is read after its own line is written. A quick
    // page starts right after the call, and is not taken for the tool.
    let lines = [
        with_id(1, 2, "/"),
        with_id(2, 20, "/orders"),
        mcp(0, 80),
        with_id(50, 10, "/late"),
    ];
    let traffic = traffic(&lines.join("\n"));
    assert_eq!(traffic.tool_calls, 1);
    let kept: Vec<_> = traffic
        .served
        .iter()
        .map(|r| (r.start / 1000 - NOON, r.end / 1000 - NOON))
        .collect();
    assert_eq!(kept, [(0, 80), (1, 3), (50, 60)]);
    assert_eq!(traffic.routes[traffic.served[0].route], "GET /orders");
    assert_eq!(refused_at(&traffic, 1), [1, 50]);
}

#[test]
fn a_request_that_starts_late_in_an_mcp_request_is_not_its_tool() {
    let lines = [with_id(10, 5, "/orders"), mcp(0, 20)];
    assert_eq!(traffic(&lines.join("\n")).tool_calls, 1);
    let lines = [with_id(11, 5, "/orders"), mcp(0, 20)];
    assert_eq!(traffic(&lines.join("\n")).tool_calls, 0);
}

#[test]
fn the_inner_request_can_seem_to_start_first() {
    let lines = [with_id(9, 41, "/orders"), mcp(10, 41)];
    assert_eq!(traffic(&lines.join("\n")).tool_calls, 1);
    let lines = [with_id(8, 42, "/orders"), mcp(10, 41)];
    assert_eq!(traffic(&lines.join("\n")).tool_calls, 0);
}

#[test]
fn an_mcp_request_that_is_no_tool_call_keeps_its_place() {
    let lines = [
        // Lists the tools: nothing runs inside it.
        mcp(0, 5),
        // One inner request answers for one of these two.
        with_id(11, 8, "/orders"),
        mcp(10, 10),
        mcp(10, 11),
        // The server shed this call.
        with_id(31, 1, "/orders"),
        mcp(30, 5).replace("200", "503"),
        // Not a POST, so not an MCP call.
        with_id(41, 1, "/orders"),
        line(40, 5, "/feed"),
    ];
    let traffic = traffic(&lines.join("\n"));
    assert_eq!(traffic.tool_calls, 1);
    assert_eq!(traffic.served.len(), 7);
    assert_eq!(traffic.unavailable, 1);
}

#[test]
fn a_log_without_request_ids_keeps_every_request() {
    let traffic = traffic(&[line(1, 48, "/a"), mcp(0, 50)].join("\n"));
    assert_eq!(traffic.tool_calls, 0);
    assert_eq!(in_flight(&traffic.served).peak, 2);
}

#[test]
fn the_peak_is_the_lowest_ceiling_that_refuses_nothing() {
    // A fixed scatter of overlapping requests.
    let requests: Vec<(i64, i64)> = (0..400)
        .map(|i| ((i * 7919) % 1000, (i * 104_729) % 90))
        .collect();
    let traffic = traffic(&log(&requests));
    let peak = in_flight(&traffic.served).peak;
    // Counted the slow way: the most requests that run at any start.
    let slow = traffic
        .served
        .iter()
        .enumerate()
        .map(|(i, at)| {
            let (before, start) = (&traffic.served[..=i], at.start);
            before
                .iter()
                .enumerate()
                .filter(|(j, r)| *j == i || r.end > start)
                .count()
        })
        .max()
        .unwrap();
    assert!(peak > 10, "{peak}");
    assert_eq!(peak, slow);
    assert!(refused(&traffic.served, peak).is_empty());
    assert!(!refused(&traffic.served, peak - 1).is_empty());
}

#[test]
fn a_short_burst_is_the_peak_but_not_the_usual_count() {
    // One request at a time for 10 s, and 20 at once for 50 ms of it.
    let mut requests: Vec<(i64, i64)> = (0..100).map(|i| (i * 100, 100)).collect();
    requests.extend((0..20).map(|_| (5_000, 50)));
    let in_flight = in_flight(&traffic(&log(&requests)).served);
    assert_eq!((in_flight.peak, in_flight.usual), (21, 1));
}

#[test]
fn an_idle_log_and_requests_of_no_length_are_measured() {
    let idle = in_flight(&traffic(&log(&[(0, 1), (60_000, 1)])).served);
    assert_eq!((idle.peak, idle.usual), (1, 0));
    let instant = in_flight(&traffic(&log(&[(0, 0), (0, 0)])).served);
    assert_eq!((instant.peak, instant.usual), (1, 0));
}

#[test]
fn probes_and_lines_that_are_no_request_take_no_place() {
    let untimed = r#"{"fields":{"route":"/a","status":200,"duration_ms":1}}"#;
    let text = [
        &line(0, 100, "/actuator/prometheus"),
        &line(0, 100, "/ready"),
        &line(0, 100, "/a"),
        untimed,
        "Listening on 0.0.0.0:3000",
        "# a comment",
    ]
    .join("\n");
    let traffic = traffic(&text);
    assert_eq!(traffic.served.len(), 1);
    assert_eq!((traffic.untimed, traffic.skipped), (1, 1));
    let (report, refuses) = render(&traffic, &limit(1), "app.log");
    assert!(!refuses);
    assert!(report.contains("(1 request(s) without a timestamp left out)"));
    assert!(report.contains("(1 non-request line(s) skipped)"));
}

#[test]
fn a_log_without_a_request_the_ceiling_counts_is_an_error() {
    let gate = Gate::new(&AutumnConfig::default(), false);
    for text in ["", "hello", &line(0, 1, "/health")] {
        assert!(matches!(
            read(&gate, text.as_bytes()),
            Err(ReplayError::NoRequest)
        ));
    }
}

#[test]
fn the_report_names_the_refused_routes_and_when() {
    let mut lines: Vec<String> = (0..3).map(|i| line(1_000 + i, 10, "/checkout")).collect();
    lines.push(line(2_000, 10, "/about"));
    lines.push(line(0, 5_000, "/slow"));
    let (report, refuses) = render(&traffic(&lines.join("\n")), &limit(1), "shop-1.log");
    assert!(refuses);
    assert_eq!(
        report,
        "\u{1F342} Load-shed replay: shop-1.log (5 request(s), 2026-12-28 12:00:00 to \
         2026-12-28 12:00:05 UTC)\n\
         \n   In flight: 4 at the peak (2026-12-28 12:00:01), 1 or fewer for 99% of the time.\n   \
         \u{274C} Ceiling 1 (--limit): refuses 4 of 5 request(s), 80.00%, from 2026-12-28 \
         12:00:01 to 2026-12-28 12:00:02:\n             3  GET /checkout\n             1  GET \
         /about\n   The lowest ceiling that refuses none of these requests: 4.\n"
    );
}

#[test]
fn the_report_counts_the_routes_it_does_not_name() {
    let lines: Vec<String> = (0..8).map(|i| line(i, 1_000, &format!("/r{i}"))).collect();
    let (report, _) = render(&traffic(&lines.join("\n")), &limit(1), "a");
    assert!(
        report.contains("GET /r5\n      and 2 more route(s)\n"),
        "{report}"
    );
}

#[test]
fn a_log_that_steps_back_in_time_is_called_out() {
    let joined = [line(0, 1, "/a"), line(9_000, 1, "/a"), line(0, 1, "/a")].join("\n");
    let (report, _) = render(&traffic(&joined), &limit(9), "a");
    assert!(report.contains("goes back in time 1 time(s)"), "{report}");
    // Two requests that end together can swap lines.
    let swapped = [line(5, 1, "/a"), line(4, 1, "/a")].join("\n");
    let (report, _) = render(&traffic(&swapped), &limit(9), "a");
    assert!(!report.contains("back in time"), "{report}");
}

#[test]
fn answers_that_are_already_503_are_called_out() {
    let text = line(0, 1, "/a").replace("200", "503");
    let (report, _) = render(&traffic(&text), &limit(9), "a");
    assert!(
        report.contains("1 of the answers are already 503"),
        "{report}"
    );
}

#[test]
fn the_ceiling_is_the_one_the_app_resolves() {
    let resolved = |toml: &str| {
        let ceiling = Ceiling::new(&config(toml), None).unwrap();
        (ceiling.limits, ceiling.source)
    };
    let explicit = "[server]\nmax_concurrent_requests = 64\n";
    assert_eq!(
        resolved(explicit),
        (vec![64], "server.max_concurrent_requests".to_owned())
    );
    assert_eq!(resolved("").0, [0usize; 0]);
    assert_eq!(
        resolved("[server]\nmax_concurrent_requests = 0\n").0,
        [0usize; 0]
    );
    let ceiling = Ceiling::new(&prod("[database]\npool_size = 20\n"), None).unwrap();
    assert_eq!(
        (ceiling.limits, ceiling.source.as_str()),
        (vec![640], "profile default")
    );
    let adaptive =
        "[server]\nmax_concurrent_requests = 64\n[server.admission]\nmode = \"adaptive\"\n";
    assert_eq!(resolved(adaptive), (vec![8, 64], "adaptive".to_owned()));
}

#[test]
fn a_capacity_contract_counts_whatever_host_measured_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capacity.lock");
    std::fs::write(&path, CONTRACT).unwrap();
    let mut config = prod("");
    config.server.capacity_contract = Some(path.display().to_string());
    let ceiling = Ceiling::new(&config, None).unwrap();
    assert_eq!(ceiling.limits, [12]);
    assert_eq!(ceiling.source, "capacity contract");

    // A contract the app cannot read gives the default of the profile.
    std::fs::write(&path, "not a contract").unwrap();
    let ceiling = Ceiling::new(&config, None).unwrap();
    assert_eq!(ceiling.source, "profile default");
}

#[test]
fn the_highest_adaptive_limit_decides() {
    let config = config(
        "[server]\nmax_concurrent_requests = 10\n[server.admission]\nmode = \"adaptive\"\nmin_limit = 2\n",
    );
    let ceiling = Ceiling::new(&config, None).unwrap();
    let burst = |n: i64| traffic(&log(&(0..n).map(|_| (0, 10)).collect::<Vec<_>>()));
    let (report, refuses) = render(&burst(5), &ceiling, "a");
    assert!(!refuses);
    assert!(
        report.contains("Ceiling 2 (adaptive): refuses 3 of 5"),
        "{report}"
    );
    assert!(
        report.contains("Ceiling 10 (adaptive): refuses none"),
        "{report}"
    );
    assert!(render(&burst(11), &ceiling, "a").1);
}

#[test]
fn a_share_for_ordinary_requests_lowers_the_places() {
    let shared = |share: &str| {
        let toml = format!("[server.admission.partitions]\ndefault = {share}\nsheddable = 0.0\n");
        Ceiling::new(&config(&toml), Some(10)).unwrap()
    };
    let five = traffic(&log(&[(0, 9); 5]));
    let six = traffic(&log(&[(0, 9); 6]));
    let half = shared("0.5");
    assert!(!render(&five, &half, "a").1);
    let (report, refuses) = render(&six, &half, "a");
    assert!(refuses);
    assert!(
        report.contains("refuses none of these requests: 12."),
        "{report}"
    );
    let (report, refuses) = render(&five, &shared("0.0"), "a");
    assert!(refuses);
    assert!(
        report.contains("default = 0 refuses every request"),
        "{report}"
    );
}

#[test]
fn a_profile_without_a_ceiling_says_how_to_try_one() {
    let ceiling = Ceiling::new(&AutumnConfig::default(), None).unwrap();
    let (report, refuses) = render(&traffic(&log(&[(0, 9); 3])), &ceiling, "a");
    assert!(!refuses);
    assert!(report.contains("AUTUMN_ENV=prod"), "{report}");
    assert!(report.contains("none of these requests: 3."), "{report}");
}

#[test]
fn each_log_is_judged_alone_and_one_refusal_sets_the_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let two = file("two.log", &log(&[(0, 9), (0, 9)]));
    let also_two = file("also-two.log", &log(&[(0, 9), (0, 9)]));
    let three = file("three.log", &log(&[(0, 9), (0, 9), (0, 9)]));
    let config = AutumnConfig::default();
    let code = |logs: &[&PathBuf]| {
        let logs: Vec<PathBuf> = logs.iter().map(|&log| log.clone()).collect();
        run_with(&config, &logs, Some(2)).map_or_else(|exit| exit.code(), |()| 0)
    };
    assert_eq!(code(&[&two, &also_two]), 0);
    assert_eq!(code(&[&three, &two]), EXIT_REFUSED);
    assert_eq!(code(&[&two, &dir.path().join("gone.log")]), 1);
}
