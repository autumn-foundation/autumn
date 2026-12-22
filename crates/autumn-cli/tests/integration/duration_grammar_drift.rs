//! The two copies of Autumn's duration grammar must agree.
//!
//! `autumn_web::task::parse_duration` reads durations from config at run time
//! (`security.rate_limit.limiters.*.per`, retention sweeps, and the expansion
//! of `#[repository(retention(...))]`).
//! `autumn_macros_support::duration::parse_duration_secs` checks them at
//! expansion (`#[throttle(per)]`, `#[scheduled(every)]`, `#[cached(ttl)]`,
//! `#[autumn_web::main(thread_keep_alive)]`). A proc-macro crate cannot call
//! into `autumn-web`, so the grammar is written twice. This test is what
//! keeps a spelling from compiling in one place and failing in the other.
//! `autumn-cli` is the one crate that links both.

use autumn_macros_support::duration::parse_duration_secs;
use autumn_web::task::parse_duration;
use proptest::prelude::*;

fn runtime_secs(s: &str) -> Option<u64> {
    parse_duration(s).map(|d| d.as_secs())
}

#[test]
fn the_runtime_and_expansion_parsers_agree_on_known_spellings() {
    for s in [
        "1s",
        "30s",
        "1m",
        "1h",
        "1d",
        "1h 30m",
        "1h30m",
        " 5s ",
        "05s",
        "0s 5s",
        "18446744073709551615s",
        "",
        " ",
        "0s",
        "5",
        "5x",
        "1S",
        "1 hour",
        "s",
        "1.5h",
        "-1s",
        "1\ts",
        "\u{661}s",
        "18446744073709551616s",
        "18446744073709551615s1s",
        "307445734561825861m",
    ] {
        assert_eq!(
            parse_duration_secs(s).ok(),
            runtime_secs(s),
            "the two duration grammars disagree on {s:?}"
        );
    }
}

proptest! {
    #[test]
    fn the_runtime_and_expansion_parsers_agree(s in "[0-9smhdxS .\t-]{0,12}") {
        prop_assert_eq!(parse_duration_secs(&s).ok(), runtime_secs(&s), "{:?}", s);
    }

    #[test]
    fn the_runtime_and_expansion_parsers_agree_on_large_totals(
        parts in proptest::collection::vec((any::<u64>(), "[smhd]"), 1..4)
    ) {
        let mut s = String::new();
        for (n, unit) in &parts {
            s.push_str(&n.to_string());
            s.push_str(unit);
        }
        prop_assert_eq!(parse_duration_secs(&s).ok(), runtime_secs(&s), "{:?}", s);
    }
}
