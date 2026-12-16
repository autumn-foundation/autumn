use super::*;

fn triage_str(log: &str, min_level: Level) -> Triage {
    triage(log.as_bytes(), &TriageConfig::new(min_level)).expect("in-memory read")
}

fn json(level: &str, target: &str, message: &str, extra: &str) -> String {
    format!(
        r#"{{"timestamp":"2026-12-09T10:00:00Z","level":"{level}","fields":{{"message":"{message}"{extra}}},"target":"{target}"}}"#
    )
}

// --- parsing ---------------------------------------------------------------

#[test]
fn a_json_line_gives_its_level_target_time_and_fields() {
    let line = json(
        "ERROR",
        "autumn_web::job",
        "job failed",
        r#","job":"send_email","attempt":3"#,
    );
    let event = parse_event(&line).expect("a JSON event");
    assert_eq!(event.level, Level::Error);
    assert_eq!(event.target, "autumn_web::job");
    assert_eq!(event.timestamp.as_deref(), Some("2026-12-09T10:00:00Z"));
    assert_eq!(event.text, "job failed attempt=3 job=send_email");
}

#[test]
fn a_pretty_line_gives_its_level_target_and_message() {
    let line =
        r#"  2026-12-09T10:00:00.123456Z ERROR autumn_web::job: job failed, job: "send_email""#;
    let event = parse_event(line).expect("a pretty event");
    assert_eq!(event.level, Level::Error);
    assert_eq!(event.target, "autumn_web::job");
    assert_eq!(
        event.timestamp.as_deref(),
        Some("2026-12-09T10:00:00.123456Z")
    );
    assert_eq!(event.text, r#"job failed, job: "send_email""#);
}

#[test]
fn a_compact_line_skips_its_spans_to_find_the_target() {
    let line = "2026-12-09T10:00:00Z  WARN request{method=GET uri=/users/7}: shop::users: slow lookup ms=812";
    let event = parse_event(line).expect("a compact event");
    assert_eq!(event.level, Level::Warn);
    assert_eq!(event.target, "shop::users");
    assert_eq!(event.text, "slow lookup ms=812");
}

#[test]
fn fieldless_spans_before_the_target_are_skipped() {
    let line = "2026-12-09T10:00:00Z ERROR request:checkout: shop::users: user 42 not found";
    let event = parse_event(line).expect("a full-format event");
    assert_eq!(event.target, "shop::users");
    assert_eq!(event.text, "user 42 not found");

    // The same error under another span is the same family.
    let other = parse_event("2026-12-09T10:00:01Z ERROR job: shop::users: user 7 not found")
        .expect("event");
    assert_eq!(other.target, "shop::users");
    assert_eq!(template(&other.text), template(&event.text));
}

#[test]
fn nested_spans_written_without_spaces_are_skipped() {
    let line = "2026-12-09T10:00:00Z ERROR request{method=GET uri=/}:handler: shop::users: user 42 not found";
    let event = parse_event(line).expect("a nested-span event");
    assert_eq!(event.target, "shop::users");
    assert_eq!(event.text, "user 42 not found");

    let line = "ERROR outer{a=1}:inner{b={2}}: shop::db: pool exhausted";
    let event = parse_event(line).expect("nested braces");
    assert_eq!(event.target, "shop::db");
    assert_eq!(event.text, "pool exhausted");

    // A brace or an escaped quote inside a quoted field value is not a delimiter.
    let line = r#"ERROR request{value="}" note="a \"{\" b"}: shop::db: pool exhausted"#;
    let event = parse_event(line).expect("quoted braces");
    assert_eq!(event.target, "shop::db");
    assert_eq!(event.text, "pool exhausted");

    // An unclosed span is not a prefix: the line is a message with no target.
    let event = parse_event("ERROR broken{a=1 boom").expect("event");
    assert_eq!(event.target, "");
    assert_eq!(event.text, "broken{a=1 boom");
}

#[test]
fn a_dotted_target_matches_its_json_twin() {
    let text = parse_event(
        "2026-12-09T10:00:00Z ERROR request: autumn.fault_injection: fault injection is not installed",
    )
    .expect("text event");
    let json = parse_event(&json(
        "ERROR",
        "autumn.fault_injection",
        "fault injection is not installed",
        "",
    ))
    .expect("json event");
    assert_eq!(text.target, "autumn.fault_injection");
    assert_eq!(text.target, json.target);
    assert_eq!(text.text, json.text);
}

#[test]
fn a_dotted_label_that_opens_the_message_stays_in_it() {
    let text = parse_event(
        "ERROR autumn_web::inbound_mail: inbound_mail.ses: could not parse SNS signing cert PEM",
    )
    .expect("text event");
    assert_eq!(text.target, "autumn_web::inbound_mail");
    assert_eq!(
        text.text,
        "inbound_mail.ses: could not parse SNS signing cert PEM"
    );
}

#[test]
fn words_ending_in_a_colon_after_the_target_stay_in_the_message() {
    let event = parse_event("ERROR shop::db: error: pool exhausted").expect("event");
    assert_eq!(event.target, "shop::db");
    assert_eq!(event.text, "error: pool exhausted");
    let event = parse_event("ERROR shop: error: pool exhausted").expect("event");
    assert_eq!(
        event.target, "shop",
        "with no module path the first word is the target"
    );
    assert_eq!(event.text, "error: pool exhausted");
    let event = parse_event("WARN span{a=1}: boom").expect("event");
    assert_eq!(event.target, "");
    assert_eq!(event.text, "boom");
}

#[test]
fn ansi_colours_are_ignored() {
    let line = "\u{1b}[2m2026-12-09T10:00:00Z\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m \u{1b}[2mshop\u{1b}[0m: boom";
    let event = parse_event(line).expect("a coloured event");
    assert_eq!(event.level, Level::Error);
    assert_eq!(event.target, "shop");
    assert_eq!(event.text, "boom");
}

#[test]
fn a_line_with_no_level_is_not_an_event() {
    assert!(parse_event("    at crates/shop/src/main.rs:12").is_none());
    assert!(parse_event("just some text").is_none());
    assert!(parse_event(r#"{"duration_ms": 12}"#).is_none());
    assert!(parse_event("{not json").is_none());
}

#[test]
fn a_message_that_mentions_a_level_later_is_not_misread() {
    // Only the leading tokens can be the level.
    assert!(parse_event("the user typed ERROR into the search box today").is_none());
}

// --- templates -------------------------------------------------------------

#[test]
fn every_word_with_a_digit_becomes_a_placeholder() {
    assert_eq!(
        template("user 42 not found at /users/42/edit"),
        "user <*> not found at /users/<*>/edit"
    );
    assert_eq!(
        template("order 3f2a9c1e-77b0-4c2d-9e1a-0c5b8d6f4a21 from 10.0.0.12 took 812ms"),
        "order <*> from <*>.<*>.<*>.<*> took <*>"
    );
    assert_eq!(
        template("connection refused"),
        "connection refused",
        "a message with no variable part is its own template"
    );
}

#[test]
fn similarity_is_the_jaccard_of_the_word_sets() {
    let a = words("job failed error connection refused");
    let b = words("job failed: error = Connection refused!");
    assert!((jaccard(&a, &b) - 1.0).abs() < f64::EPSILON);
    let c = words("user not found");
    let d = words("order not found");
    assert!((jaccard(&c, &d) - 0.5).abs() < f64::EPSILON);
    assert!((jaccard(&words(""), &words("")) - 1.0).abs() < f64::EPSILON);
}

// --- grouping --------------------------------------------------------------

#[test]
fn lines_that_differ_only_in_ids_are_one_family() {
    let log = [
        json("ERROR", "shop", "user 1 not found", ""),
        json("ERROR", "shop", "user 22 not found", ""),
        json("ERROR", "shop", "user 333 not found", ""),
        json("ERROR", "shop", "payment declined", ""),
    ]
    .join("\n");
    let triage = triage_str(&log, Level::Warn);
    assert_eq!(triage.events, 4);
    assert_eq!(triage.families.len(), 2);
    let top = &triage.families[0];
    assert_eq!(top.count, 3);
    assert_eq!(top.template, "user <*> not found");
    assert_eq!(top.example, "user 1 not found");
    assert_eq!(top.first.line, 1);
    assert_eq!(top.last.line, 3);
    assert_eq!(triage.families[1].count, 1);
}

#[test]
fn near_identical_templates_merge_into_one_family() {
    // The same failure with an optional trailing field: two templates, one
    // family at the default similarity.
    let log = [
        json(
            "ERROR",
            "shop::db",
            "query failed: connection reset by peer",
            "",
        ),
        json(
            "ERROR",
            "shop::db",
            "query failed: connection reset by peer (retrying)",
            "",
        ),
        json(
            "ERROR",
            "shop::db",
            "query failed: connection reset by peer",
            "",
        ),
    ]
    .join("\n");
    let triage = triage_str(&log, Level::Warn);
    assert_eq!(triage.families.len(), 1);
    let family = &triage.families[0];
    assert_eq!(family.count, 3);
    assert_eq!(family.variants, 2);
    assert_eq!(
        family.template, "query failed: connection reset by peer",
        "the most frequent template names the family"
    );
}

#[test]
fn different_targets_or_levels_never_merge() {
    let log = [
        json("ERROR", "shop::a", "cache miss storm", ""),
        json("ERROR", "shop::b", "cache miss storm", ""),
        json("WARN", "shop::a", "cache miss storm", ""),
    ]
    .join("\n");
    assert_eq!(triage_str(&log, Level::Warn).families.len(), 3);
}

#[test]
fn the_level_floor_filters_events() {
    let log = [
        json("INFO", "shop", "request served", ""),
        json("WARN", "shop", "slow query", ""),
        json("ERROR", "shop", "boom", ""),
    ]
    .join("\n");
    let warn = triage_str(&log, Level::Warn);
    assert_eq!(warn.events, 2);
    assert_eq!(warn.lines, 3);
    let error = triage_str(&log, Level::Error);
    assert_eq!(error.events, 1);
    assert_eq!(error.families[0].template, "boom");
}

#[test]
fn families_are_ordered_by_count_then_first_seen() {
    let log = [
        json("ERROR", "shop", "beta failure", ""),
        json("ERROR", "shop", "alpha failure", ""),
        json("ERROR", "shop", "gamma failure here", ""),
        json("ERROR", "shop", "gamma failure here", ""),
    ]
    .join("\n");
    let triage = triage_str(&log, Level::Warn);
    let templates: Vec<_> = triage
        .families
        .iter()
        .map(|f| f.template.as_str())
        .collect();
    assert_eq!(
        templates,
        ["gamma failure here", "beta failure", "alpha failure"]
    );
}

#[test]
fn templates_past_the_cap_are_counted_not_kept() {
    let log: String = (0..10)
        .map(|i| {
            json(
                "ERROR",
                &format!(
                    "shop::m{}",
                    ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"][i]
                ),
                "boom",
                "",
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut config = TriageConfig::new(Level::Warn);
    config.max_templates = 4;
    let triage = triage(log.as_bytes(), &config).expect("read");
    assert_eq!(triage.events, 10);
    assert_eq!(triage.families.len(), 4);
    assert_eq!(triage.overflow, 6);
}

#[test]
fn pretty_continuation_lines_and_noise_are_skipped() {
    let log = "\
  2026-12-09T10:00:00Z ERROR shop: boom
    at src/main.rs:12
    in shop::handler with id: 4

not a log line
";
    let triage = triage_str(log, Level::Warn);
    assert_eq!(triage.events, 1);
    assert_eq!(triage.families.len(), 1);
}

// --- baseline --------------------------------------------------------------

#[test]
fn a_family_the_baseline_never_saw_is_new() {
    let baseline = triage_str(
        &[
            json("ERROR", "shop", "user 1 not found", ""),
            json("WARN", "shop", "slow query 120ms", ""),
        ]
        .join("\n"),
        Level::Warn,
    );
    let candidate = triage_str(
        &[
            json("ERROR", "shop", "user 9 not found", ""),
            json("ERROR", "shop", "user 9 not found", ""),
            json(
                "ERROR",
                "shop",
                "template render panicked: missing field title",
                "",
            ),
        ]
        .join("\n"),
        Level::Warn,
    );
    let seen = compare(&candidate, &baseline, DEFAULT_SIMILARITY);
    assert_eq!(seen, vec![Some(1), None]);
}

#[test]
fn a_reworded_family_still_matches_its_baseline() {
    let baseline = triage_str(
        &json(
            "ERROR",
            "shop::db",
            "query failed: connection reset by peer",
            "",
        ),
        Level::Warn,
    );
    let candidate = triage_str(
        &json(
            "ERROR",
            "shop::db",
            "query failed: connection reset by peer (retrying)",
            "",
        ),
        Level::Warn,
    );
    assert_eq!(
        compare(&candidate, &baseline, DEFAULT_SIMILARITY),
        vec![Some(1)]
    );
}

// --- report and exit codes -------------------------------------------------

#[test]
fn the_report_names_each_family_and_marks_new_ones() {
    let candidate = triage_str(
        &[
            json("ERROR", "shop", "user 9 not found", ""),
            json("ERROR", "shop", "template render panicked", ""),
        ]
        .join("\n"),
        Level::Warn,
    );
    let report = render(
        &candidate,
        Some(&Baseline {
            seen: vec![Some(4), None],
            overflow: 0,
        }),
        "canary.log",
        20,
    );
    assert!(report.contains("2 families"), "{report}");
    assert!(report.contains("user <*> not found"), "{report}");
    assert!(report.contains("NEW"), "{report}");
    assert!(report.contains("baseline 4"), "{report}");
    assert!(report.contains("1 new family"), "{report}");
    assert!(report.contains("2026-12-09T10:00:00Z"), "{report}");
}

#[test]
fn the_report_lists_at_most_top_families() {
    let log = [
        json("ERROR", "shop", "alpha", ""),
        json("ERROR", "shop", "beta", ""),
        json("ERROR", "shop", "gamma", ""),
    ]
    .join("\n");
    let report = render(&triage_str(&log, Level::Warn), None, "app.log", 2);
    assert!(
        report.contains("alpha") && report.contains("beta"),
        "{report}"
    );
    assert!(!report.contains("gamma"), "{report}");
    assert!(report.contains("1 more"), "{report}");
}

#[test]
fn a_log_with_no_events_says_so() {
    let report = render(&triage_str("", Level::Warn), None, "app.log", 20);
    assert!(report.contains("no WARN or ERROR event"), "{report}");
}

fn write_log(dir: &tempfile::TempDir, name: &str, lines: &[String]) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, lines.join("\n")).expect("write log");
    path
}

#[test]
fn run_exits_two_only_when_the_candidate_has_a_new_family() {
    let dir = tempfile::tempdir().expect("tempdir");
    let stable = write_log(
        &dir,
        "stable.log",
        &[json("ERROR", "shop", "user 1 not found", "")],
    );
    let same = write_log(
        &dir,
        "same.log",
        &[json("ERROR", "shop", "user 2 not found", "")],
    );
    let worse = write_log(
        &dir,
        "worse.log",
        &[
            json("ERROR", "shop", "user 2 not found", ""),
            json("ERROR", "shop", "db pool exhausted", ""),
        ],
    );
    let opts = |log: &Path, baseline: Option<&Path>| TriageOptions {
        log: log.to_path_buf(),
        baseline: baseline.map(Path::to_path_buf),
        min_level: Level::Warn,
        similarity: DEFAULT_SIMILARITY,
        top: 20,
        max_templates: DEFAULT_MAX_TEMPLATES,
    };
    assert_eq!(run(&opts(&worse, None)), 0, "no baseline, no verdict");
    assert_eq!(run(&opts(&same, Some(&stable))), 0);
    assert_eq!(run(&opts(&worse, Some(&stable))), EXIT_NEW_FAMILIES);
    assert_eq!(run(&opts(&dir.path().join("missing.log"), None)), 1);
    assert_eq!(run(&opts(&worse, Some(&dir.path().join("missing.log")))), 1);
}

#[test]
fn run_refuses_a_similarity_out_of_range_and_two_standard_inputs() {
    let opts = |similarity: f64, baseline: Option<&str>| TriageOptions {
        log: PathBuf::from("-"),
        baseline: baseline.map(PathBuf::from),
        min_level: Level::Warn,
        similarity,
        top: 20,
        max_templates: DEFAULT_MAX_TEMPLATES,
    };
    assert_eq!(run(&opts(1.5, None)), 1);
    assert_eq!(run(&opts(-0.1, None)), 1);
    assert_eq!(run(&opts(DEFAULT_SIMILARITY, Some("-"))), 1);
}

#[test]
fn an_overflowing_log_gives_no_baseline_verdict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let targets = ["a", "b", "c", "d"];
    let stable = write_log(
        &dir,
        "stable.log",
        &targets[..2]
            .iter()
            .map(|t| json("ERROR", &format!("shop::{t}"), "boom", ""))
            .collect::<Vec<_>>(),
    );
    // The canary's new family (shop::d) arrives past a cap of 2 templates.
    let canary = write_log(
        &dir,
        "canary.log",
        &targets
            .iter()
            .map(|t| json("ERROR", &format!("shop::{t}"), "boom", ""))
            .collect::<Vec<_>>(),
    );
    let opts = |log: &Path, baseline: &Path, max_templates: usize| TriageOptions {
        log: log.to_path_buf(),
        baseline: Some(baseline.to_path_buf()),
        min_level: Level::Warn,
        similarity: DEFAULT_SIMILARITY,
        top: 20,
        max_templates,
    };
    assert_eq!(
        run(&opts(&canary, &stable, 2)),
        1,
        "candidate overflow is incomplete"
    );
    assert_eq!(
        run(&opts(&stable, &canary, 2)),
        1,
        "baseline overflow is incomplete"
    );
    assert_eq!(run(&opts(&canary, &stable, 10)), EXIT_NEW_FAMILIES);

    let config = TriageConfig {
        max_templates: 2,
        ..TriageConfig::new(Level::Warn)
    };
    let candidate = triage(
        std::fs::File::open(&canary)
            .map(std::io::BufReader::new)
            .expect("open"),
        &config,
    )
    .expect("read");
    let report = render(
        &candidate,
        Some(&Baseline {
            seen: vec![Some(1), Some(1)],
            overflow: 3,
        }),
        "canary.log",
        20,
    );
    assert!(report.contains("Verdict: incomplete"), "{report}");
    assert!(
        report.contains("3 baseline events were not grouped"),
        "{report}"
    );
    assert!(!report.contains("no new family"), "{report}");
}

#[test]
fn a_rarer_variant_seen_first_widens_the_family_span() {
    // The rarer template comes first and last, so the family's first and
    // last lines are the variant's, not its most frequent template's.
    let log = [
        "ERROR shop: query failed: connection reset by peer (retrying)",
        "ERROR shop: query failed: connection reset by peer",
        "ERROR shop: query failed: connection reset by peer",
        "ERROR shop: query failed: connection reset by peer",
        "ERROR shop: query failed: connection reset by peer (retrying)",
    ]
    .join("\n");
    let triage = triage_str(&log, Level::Warn);
    assert_eq!(triage.families.len(), 1);
    let family = &triage.families[0];
    assert_eq!(family.template, "query failed: connection reset by peer");
    assert_eq!((family.first.line, family.last.line), (1, 5));
    assert!(family.first.timestamp.is_none());
    assert_eq!(family.first.to_string(), "line 1");

    let report = render(&triage, None, "app.log", 20);
    assert!(
        report.contains("first line 1, last line 5; 2 variants"),
        "{report}"
    );
}

#[test]
fn the_report_names_its_level_floor_and_handles_bare_lines() {
    let error_line = format!("ERROR {}", "word ".repeat(60));
    let log = format!("INFO started\nDEBUG tick\n{error_line}");

    let errors = render(&triage_str("INFO started", Level::Error), None, "a.log", 20);
    assert!(errors.contains("no ERROR event in 1 lines"), "{errors}");

    let info = render(&triage_str(&log, Level::Info), None, "a.log", 20);
    assert!(
        info.contains("2 families in 2 INFO or higher events"),
        "{info}"
    );
    assert!(
        info.contains("ERROR  -  x1"),
        "no target prints as -: {info}"
    );

    let debug = triage_str(&log, Level::Debug);
    assert_eq!(debug.events, 3);
    assert!(render(&debug, None, "a.log", 20).contains("DEBUG or higher"));
    assert_eq!(
        triage_str("TRACE x", Level::Trace).families[0]
            .level
            .as_str(),
        "TRACE"
    );

    // An example longer than the display limit is cut with an ellipsis; a
    // masked template differs from it, so the example is shown.
    let long_digits = format!("ERROR shop: {}7", "word ".repeat(60));
    let report = render(&triage_str(&long_digits, Level::Warn), None, "a.log", 20);
    assert!(report.contains("e.g. word word"), "{report}");
    assert!(report.contains('…'), "{report}");
}

// --- panic sites -----------------------------------------------------------

/// The frames an Autumn panic event carries with `RUST_BACKTRACE=1`: the
/// reporting hook, the panic machinery, the indexing code, then the app.
fn panic_frames(app_frame: &str) -> String {
    [
        "   0: autumn_web::reporting::ensure_panic_hook::{closure#0}::{closure#0}",
        "   1: std::panicking::panic_with_hook",
        "   2: std::panicking::panic_handler::{closure#0}",
        "   3: std::sys::backtrace::__rust_end_short_backtrace::<std::panicking::panic_handler::{closure#0}, !>",
        "   4: __rustc::rust_begin_unwind",
        "   5: core::panicking::panic_fmt",
        "   6: core::panicking::panic_bounds_check",
        "   7: <usize as core::slice::index::SliceIndex<[T]>>::index",
        "   8: <alloc::vec::Vec<T, A> as core::ops::index::Index<I>>::index",
        &format!("   9: {app_frame}"),
        "             at ./src/main.rs:41:5",
        "  10: <F as axum::handler::Handler<(M, T1), S>>::call::{closure#0}",
        "  11: autumn_web::middleware::request_id::RequestIdLayer::call::{closure#0}",
        "  12: tokio::runtime::task::harness::Harness<T, S>::poll",
        "  13: std::thread::local::LocalKey<T>::with",
        "  14: main",
        "  15: __libc_start_main_impl",
        "  16: _start",
    ]
    .join("\n")
}

/// The panic event Autumn's log reporter writes, as one JSON line.
fn panic_json(message: &str, route: &str, backtrace: &str) -> String {
    let fields = serde_json::json!({
        "message": format!("handler panic captured: {message}"),
        "status": "500 Internal Server Error",
        "method": "GET",
        "route": route,
        "request_id": "00000000-0000-4000-8000-000000000001",
        "backtrace": backtrace,
    });
    serde_json::json!({
        "timestamp": "2026-12-10T07:18:41.047507Z",
        "level": "ERROR",
        "fields": fields,
        "target": "autumn_web::reporting",
    })
    .to_string()
}

const NO_BACKTRACE: &str = "(set RUST_BACKTRACE=1 to capture)";

#[test]
fn the_panic_site_is_the_first_frame_past_the_panic_machinery() {
    assert_eq!(
        panic_site(&panic_frames("shop::orders::show::{closure#0}")).as_deref(),
        Some("shop::orders::show::{closure#0}")
    );
    // A frame written with its symbol hash names the same site.
    assert_eq!(
        panic_site(&panic_frames("shop::orders::show::h0123456789abcdef")).as_deref(),
        Some("shop::orders::show")
    );
    // A panic inside the framework is the framework's site.
    assert_eq!(
        panic_site(&panic_frames("autumn_web::form::Form<T>::parse")).as_deref(),
        Some("autumn_web::form::Form<T>::parse")
    );
    // A trait impl on an app type is the app's frame.
    assert_eq!(
        panic_site(&panic_frames("<shop::Cart as core::ops::Drop>::drop")).as_deref(),
        Some("<shop::Cart as core::ops::Drop>::drop")
    );
}

#[test]
fn a_backtrace_with_no_site_past_the_machinery_has_none() {
    assert_eq!(panic_site(NO_BACKTRACE), None);
    assert_eq!(panic_site(""), None);
    // The two frames every Autumn panic shares say nothing about where.
    assert_eq!(
        panic_site(
            "   0: autumn_web::reporting::ensure_panic_hook::{closure#0}::{closure#0}\n   1: std::panicking::panic_with_hook"
        ),
        None
    );
}

#[test]
fn a_backtrace_field_leaves_the_text_and_gives_the_site() {
    let line = panic_json("boom 7", "/e/panic/{n}", &panic_frames("shop::boom"));
    let event = parse_event(&line).expect("a JSON event");
    assert_eq!(event.site.as_deref(), Some("shop::boom"));
    assert!(!event.text.contains("backtrace"), "{}", event.text);
    assert!(!event.text.contains("panicking"), "{}", event.text);
    assert!(event.text.starts_with("handler panic captured: boom 7"));

    // The placeholder written without RUST_BACKTRACE leaves the text too, so
    // the same panic reads the same with the variable set or unset.
    let unset = parse_event(&panic_json("boom 7", "/e/panic/{n}", NO_BACKTRACE)).expect("event");
    assert_eq!(unset.site, None);
    assert_eq!(unset.text, event.text);
}

#[test]
fn a_backtrace_field_in_text_formats_leaves_the_text_and_gives_the_site() {
    let escaped = panic_frames("shop::boom").replace('\n', "\\n");
    let pretty = format!(
        r#"  2026-12-10T09:57:54.385429Z ERROR autumn_web::reporting: handler panic captured: boom 7, status: 500 Internal Server Error, method: "GET", route: "/e/{{n}}", backtrace: "{escaped}\n", request_id: "abc-1""#
    );
    let compact = format!(
        r#"2026-12-10T09:57:54.439250Z ERROR autumn_web::reporting: handler panic captured: boom 7 status=500 Internal Server Error method="GET" route="/e/{{n}}" backtrace="{escaped}\n" request_id="abc-1""#
    );
    let event = parse_event(&pretty).expect("a pretty event");
    assert_eq!(event.site.as_deref(), Some("shop::boom"));
    assert_eq!(
        event.text,
        r#"handler panic captured: boom 7, status: 500 Internal Server Error, method: "GET", route: "/e/{n}", request_id: "abc-1""#
    );
    let event = parse_event(&compact).expect("a compact event");
    assert_eq!(event.site.as_deref(), Some("shop::boom"));
    assert_eq!(
        event.text,
        r#"handler panic captured: boom 7 status=500 Internal Server Error method="GET" route="/e/{n}" request_id="abc-1""#
    );

    // A quote escaped inside the backtrace does not end it.
    let quoted = r#"ERROR shop: failed backtrace="   0: shop::say::<\"hi\">\n" id=3"#;
    let event = parse_event(quoted).expect("event");
    assert_eq!(event.site.as_deref(), Some("shop::say::<\"hi\">"));
    assert_eq!(event.text, "failed id=3");
}

#[test]
fn a_new_panic_is_new_even_when_backtraces_are_captured() {
    // #3968: two panics share almost every frame, so the frames must not
    // be words of the template.
    let two_frames = "   0: autumn_web::reporting::ensure_panic_hook::{closure#0}::{closure#0}\n   1: std::panicking::panic_with_hook";
    let baseline = triage_str(
        &panic_json("boom 7", "/e/panic/{n}", two_frames),
        Level::Warn,
    );
    let candidate = triage_str(
        &panic_json(
            "index out of bounds: the len is 3 but the index is 7",
            "/e/oob/{n}",
            two_frames,
        ),
        Level::Warn,
    );
    assert_eq!(
        compare(&candidate, &baseline, DEFAULT_SIMILARITY),
        vec![None]
    );

    // With full backtraces, the panic sites tell them apart.
    let baseline = triage_str(
        &panic_json(
            "boom 7",
            "/e/panic/{n}",
            &panic_frames("hello::panic::{closure#0}"),
        ),
        Level::Warn,
    );
    let candidate = triage_str(
        &panic_json(
            "index out of bounds: the len is 3 but the index is 7",
            "/e/oob/{n}",
            &panic_frames("hello::oob::{closure#0}"),
        ),
        Level::Warn,
    );
    assert_eq!(
        compare(&candidate, &baseline, DEFAULT_SIMILARITY),
        vec![None]
    );
}

#[test]
fn panics_at_different_sites_are_different_families() {
    let log = [
        panic_json("boom 7", "/e/{n}", &panic_frames("shop::a")),
        panic_json("boom 8", "/e/{n}", &panic_frames("shop::a")),
        panic_json("boom 9", "/e/{n}", &panic_frames("shop::b")),
    ]
    .join("\n");
    let triage = triage_str(&log, Level::Warn);
    assert_eq!(triage.families.len(), 2, "{:#?}", triage.families);
    assert_eq!(triage.families[0].count, 2);
    assert_eq!(triage.families[0].site.as_deref(), Some("shop::a"));
    assert_eq!(triage.families[1].site.as_deref(), Some("shop::b"));
}

#[test]
fn a_panic_matches_its_baseline_with_or_without_a_backtrace() {
    let candidate = triage_str(
        &panic_json("boom 7", "/e/{n}", &panic_frames("shop::a")),
        Level::Warn,
    );
    // The stable replica runs without RUST_BACKTRACE: words decide.
    let unset = triage_str(&panic_json("boom 3", "/e/{n}", NO_BACKTRACE), Level::Warn);
    assert_eq!(
        compare(&candidate, &unset, DEFAULT_SIMILARITY),
        vec![Some(1)]
    );
    // Both captured, same site.
    let same = triage_str(
        &panic_json("boom 3", "/e/{n}", &panic_frames("shop::a")),
        Level::Warn,
    );
    assert_eq!(
        compare(&candidate, &same, DEFAULT_SIMILARITY),
        vec![Some(1)]
    );
    // Both captured, another site: the same words panic somewhere new.
    let elsewhere = triage_str(
        &panic_json("boom 3", "/e/{n}", &panic_frames("shop::b")),
        Level::Warn,
    );
    assert_eq!(
        compare(&candidate, &elsewhere, DEFAULT_SIMILARITY),
        vec![None]
    );
}

#[test]
fn the_report_names_the_panic_site_instead_of_printing_frames() {
    let triage = triage_str(
        &panic_json("boom 7", "/e/{n}", &panic_frames("shop::orders::show")),
        Level::Warn,
    );
    let report = render(&triage, None, "canary.log", 20);
    assert!(report.contains("     at shop::orders::show\n"), "{report}");
    assert!(!report.contains("panicking"), "{report}");
    assert!(!report.contains("tokio"), "{report}");
}

#[test]
fn a_family_without_a_site_takes_only_one_known_site() {
    // The most frequent template has no backtrace; it must not let panics at
    // two known sites share one family.
    let mut log = vec![panic_json("boom 1", "/e/{n}", NO_BACKTRACE); 3];
    log.extend(vec![
        panic_json("boom 2", "/e/{n}", &panic_frames("shop::a"));
        2
    ]);
    log.push(panic_json("boom 3", "/e/{n}", &panic_frames("shop::b")));
    let candidate = triage_str(&log.join("\n"), Level::Warn);
    assert_eq!(candidate.families.len(), 2, "{:#?}", candidate.families);
    assert_eq!(candidate.families[0].count, 5);
    assert_eq!(candidate.families[0].site.as_deref(), Some("shop::a"));
    assert_eq!(candidate.families[1].site.as_deref(), Some("shop::b"));

    let baseline = triage_str(
        &panic_json("boom 9", "/e/{n}", &panic_frames("shop::a")),
        Level::Warn,
    );
    assert_eq!(
        compare(&candidate, &baseline, DEFAULT_SIMILARITY),
        vec![Some(1), None]
    );
}

#[test]
fn an_event_carries_the_request_id_of_its_request_span() {
    let json = r#"{"level":"WARN","target":"shop","fields":{"message":"slow"},"span":{"request_id":"abc-1","name":"request"},"spans":[{"request_id":"abc-1","name":"request"}]}"#;
    assert_eq!(parse_event(json).unwrap().request.as_deref(), Some("abc-1"));
    let chained = r#"{"level":"WARN","target":"shop","fields":{"message":"slow"},"spans":[{"request_id":"abc-2","name":"request"},{"name":"handler"}]}"#;
    assert_eq!(
        parse_event(chained).unwrap().request.as_deref(),
        Some("abc-2")
    );
    let compact =
        r#"2026-12-16T10:00:00Z  WARN request{method=GET request_id="abc-3"}: shop: slow"#;
    assert_eq!(
        parse_event(compact).unwrap().request.as_deref(),
        Some("abc-3")
    );
    let bare = "2026-12-16T10:00:00Z  WARN request{request_id=abc-4}:handler: shop: slow";
    assert_eq!(parse_event(bare).unwrap().request.as_deref(), Some("abc-4"));
    assert_eq!(parse_event("WARN shop: slow").unwrap().request, None);
}
