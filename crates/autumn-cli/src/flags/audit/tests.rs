use super::*;

fn site(line: usize) -> Site {
    Site {
        file: "src/shop.rs".to_owned(),
        line,
    }
}

fn scan(reads: &[(&str, &[usize])]) -> Scan {
    Scan {
        files: 3,
        reads: reads
            .iter()
            .map(|(key, lines)| ((*key).to_owned(), lines.iter().map(|l| site(*l)).collect()))
            .collect(),
        ..Scan::default()
    }
}

fn stored(key: &str, reach: Reach, days: i64) -> StoredFlag {
    StoredFlag {
        key: key.to_owned(),
        reach,
        days,
    }
}

fn options(ignore: &[&str]) -> AuditOptions {
    AuditOptions {
        paths: vec![],
        stale_days: 30,
        ignore: ignore.iter().map(|key| (*key).to_owned()).collect(),
        strict: false,
    }
}

#[test]
fn reach_follows_the_order_the_framework_evaluates_in() {
    for (enabled, pct, list, expected) in [
        (false, 100, true, Reach::Nobody),
        (true, 100, false, Reach::Everyone),
        (true, 25, true, Reach::Percent(25)),
        (true, 0, true, Reach::AllowlistOnly),
        (true, 0, false, Reach::Nobody),
    ] {
        assert_eq!(Reach::new(enabled, pct, list), expected);
    }
}

#[test]
fn a_misspelt_key_fails_and_names_the_stored_flag() {
    let scan = scan(&[("chekout_v2", &[12, 40]), ("search", &[7])]);
    let flags = [
        stored("checkout_v2", Reach::Everyone, 3),
        stored("search", Reach::Everyone, 3),
    ];
    let audit = Audit::new(&scan, &flags, &options(&[]));
    assert!(audit.fails(&scan, false));
    let report = render(&audit, &scan, 30);
    assert!(
        report.contains("  chekout_v2  src/shop.rs:12 (+1 more)  did you mean checkout_v2?\n"),
        "{report}"
    );
    assert!(
        report.contains("In the store, but no read found"),
        "{report}"
    );
}

#[test]
fn a_similar_key_that_the_code_reads_is_not_offered() {
    let scan = scan(&[("export_v1", &[1]), ("export_v2", &[2])]);
    let flags = [stored("export_v1", Reach::Everyone, 0)];
    let audit = Audit::new(&scan, &flags, &options(&[]));
    assert_eq!(audit.missing.len(), 1);
    assert_eq!(audit.missing[0].meant, None);
}

#[test]
fn a_declared_default_fails_only_with_strict() {
    let mut scan = scan(&[("beta", &[1])]);
    scan.defaults.insert("beta".to_owned());
    let audit = Audit::new(&scan, &[], &options(&[]));
    assert!(!audit.fails(&scan, false));
    assert!(audit.fails(&scan, true));
    assert!(render(&audit, &scan, 30).contains("uses its declared default"));
}

#[test]
fn stale_flags_are_listed_oldest_first_from_the_limit_on() {
    let scan = scan(&[("a", &[1]), ("b", &[2]), ("c", &[3]), ("d", &[4])]);
    let flags = [
        stored("a", Reach::Everyone, 30),
        stored("b", Reach::Percent(25), 90),
        stored("c", Reach::Everyone, 29),
        stored("d", Reach::Nobody, 60),
    ];
    let audit = Audit::new(&scan, &flags, &options(&[]));
    let keys: Vec<_> = audit.stale.iter().map(|s| s.flag.key.as_str()).collect();
    assert_eq!(keys, ["b", "d", "a"]);
    assert!(!audit.fails(&scan, false));
    assert!(audit.fails(&scan, true));
    let report = render(&audit, &scan, 30);
    assert!(
        report.contains("on for 25% for 90 days        src/shop.rs:2: finish the rollout"),
        "{report}"
    );
    assert!(report.contains("src/shop.rs:4: delete the code behind it"));
    assert!(report.contains("src/shop.rs:1: keep the new code, delete the check"));
}

#[test]
fn an_unread_flag_is_not_certain_when_a_key_is_worked_out_at_run_time() {
    let mut scan = scan(&[]);
    scan.literals.insert("old_banner".to_owned(), site(9));
    let flags = [stored("old_banner", Reach::Nobody, 400)];
    let audit = Audit::new(&scan, &flags, &options(&[]));
    assert!(audit.stale.is_empty(), "listed once, as unread");
    assert!(audit.fails(&scan, true));
    assert!(render(&audit, &scan, 30).contains("only named at src/shop.rs:9"));

    scan.unresolved.push(site(50));
    assert!(!audit.fails(&scan, true));
    let report = render(&audit, &scan, 30);
    assert!(report.contains("1 read not judged"), "{report}");
    assert!(report.contains("can still be in use"), "{report}");
}

#[test]
fn a_file_that_is_not_rust_is_named() {
    let mut scan = scan(&[]);
    scan.skipped.push("src/broken.rs".to_owned());
    let audit = Audit::new(&scan, &[], &options(&[]));
    let report = render(&audit, &scan, 30);
    assert!(report.contains("1 file could not be read as Rust: src/broken.rs"));
}

#[test]
fn ignored_flags_are_left_out_of_every_list() {
    let scan = scan(&[("missing", &[1]), ("kill_switch", &[2])]);
    let flags = [
        stored("kill_switch", Reach::Everyone, 900),
        stored("unread", Reach::Nobody, 900),
    ];
    let ignore = options(&["missing", "kill_switch", "unread"]);
    let audit = Audit::new(&scan, &flags, &ignore);
    assert!(!audit.fails(&scan, true));
    assert!(render(&audit, &scan, 30).ends_with("\nNothing to clean up.\n"));
}
