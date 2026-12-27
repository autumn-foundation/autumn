use super::*;

fn arms(spec: &[(&str, u32, u64)]) -> Vec<srm::Arm> {
    spec.iter()
        .map(|(name, weight, observed)| srm::Arm {
            name: (*name).to_owned(),
            weight: *weight,
            observed: *observed,
        })
        .collect()
}

const fn goal(baseline: f64, lift: Option<f64>) -> Goal {
    Goal {
        baseline,
        lift,
        alpha: DEFAULT_ALPHA,
        power: DEFAULT_POWER,
    }
}

fn needed(plan: &Plan) -> Vec<u64> {
    plan.arms.iter().map(|a| a.needed.unwrap()).collect()
}

const EVEN: [(&str, u32, u64); 2] = [("control", 50, 0), ("treatment", 50, 0)];

#[test]
fn shares_parse_as_percentages_or_fractions() {
    for (text, share) in [("4%", 0.04), ("0.04", 0.04), (" 2.5 % ", 0.025)] {
        let parsed = parse_baseline(text).unwrap();
        assert!((parsed - share).abs() < 1e-12, "{text}: {parsed}");
    }
    assert_eq!(parse_lift("150%"), Ok(1.5));
    assert_eq!(parse_power("0.9"), Ok(0.9));
}

#[test]
fn a_bare_number_that_could_be_a_percentage_is_refused() {
    assert_eq!(
        parse_baseline("4"),
        Err(PlanError::AmbiguousShare("4".to_owned()))
    );
    assert!(parse_lift("10").unwrap_err().to_string().contains("10%"));
}

#[test]
fn values_out_of_range_are_refused() {
    for text in ["0%", "100%", "-4%", "0"] {
        assert!(
            matches!(parse_baseline(text), Err(PlanError::BaselineRange(_))),
            "{text}"
        );
    }
    for text in ["0%", "-10%"] {
        assert!(matches!(parse_lift(text), Err(PlanError::LiftRange(_))));
    }
    for text in ["49%", "100%"] {
        assert!(matches!(parse_power(text), Err(PlanError::PowerRange(_))));
    }
    for text in ["", "%", "nan", "inf%", "four"] {
        assert!(
            matches!(parse_baseline(text), Err(PlanError::NotAShare(_))),
            "{text}"
        );
    }
}

#[test]
fn normal_quantiles_match_the_table() {
    for (p, z) in [
        (0.05, 1.959_963_984_540_054),
        (0.01, 2.575_829_303_548_901),
        (0.4, 0.841_621_233_572_914),
        (1.0, 0.0),
    ] {
        assert!((normal_two_sided(p) - z).abs() < 1e-9, "p = {p}");
    }
}

// Reference sizes come from the textbook two-proportion formula (Fleiss), worked out outside this
// code. 10% against 12% is its best-known example.

#[test]
fn sample_sizes_match_the_textbook_formula() {
    for (baseline, lift, per_variant) in [
        (0.10, 0.20, 3_841),
        (0.04, 0.10, 39_475),
        (0.30, 0.50, 163),
        // Above one half the drop is the harder direction, and sets the size.
        (0.70, 0.10, 713),
    ] {
        let plan = plan(&arms(&EVEN), None, goal(baseline, Some(lift)), None).unwrap();
        assert_eq!(
            needed(&plan),
            [per_variant, per_variant],
            "{baseline} {lift}"
        );
    }
}

#[test]
fn an_uneven_split_needs_more_actors_in_total() {
    let spec = arms(&[("control", 90, 0), ("treatment", 10, 0)]);
    let plan = plan(&spec, None, goal(0.04, Some(0.10)), None).unwrap();
    // 216,044.52 actors for the rise, against 78,950 for an even split.
    assert_eq!(needed(&plan), [194_441, 21_605]);
}

/// `P(X = k)` for `X` binomial with `n` draws at rate `p`.
fn binomial(n: u64, k: u64, p: f64) -> f64 {
    let ln_choose = srm::ln_gamma(n as f64 + 1.0)
        - srm::ln_gamma(k as f64 + 1.0)
        - srm::ln_gamma((n - k) as f64 + 1.0);
    ((n - k) as f64)
        .mul_add((1.0 - p).ln(), (k as f64).mul_add(p.ln(), ln_choose))
        .exp()
}

/// The exact chance that the pooled z-test calls two samples of `n` different.
fn chance_of_significance(n: [u64; 2], p: [f64; 2], z: f64) -> f64 {
    let mut chance = 0.0;
    for a in 0..=n[0] {
        for b in 0..=n[1] {
            let difference = a as f64 / n[0] as f64 - b as f64 / n[1] as f64;
            let pooled = (a + b) as f64 / (n[0] + n[1]) as f64;
            let error = (pooled * (1.0 - pooled) * (1.0 / n[0] as f64 + 1.0 / n[1] as f64)).sqrt();
            if difference.abs() > z * error {
                chance = binomial(n[0], a, p[0]).mul_add(binomial(n[1], b, p[1]), chance);
            }
        }
    }
    chance
}

#[test]
fn a_planned_sample_has_the_promised_power_and_false_alarm_rate() {
    for weights in [[50, 50], [70, 30]] {
        let spec = arms(&[("control", weights[0], 0), ("treatment", weights[1], 0)]);
        let plan = plan(&spec, None, goal(0.3, Some(0.5)), None).unwrap();
        let n = [plan.arms[0].needed.unwrap(), plan.arms[1].needed.unwrap()];
        let z = normal_two_sided(0.05);
        for changed in [0.45, 0.15] {
            let power = chance_of_significance(n, [0.3, changed], z);
            assert!(power > 0.79, "{weights:?} to {changed}: {power}");
        }
        let power = chance_of_significance(n, [0.3, 0.45], z);
        assert!(power < 0.82, "{weights:?}: {power} is more than asked for");
        let false_alarms = chance_of_significance(n, [0.3, 0.3], z);
        assert!((0.04..0.06).contains(&false_alarms), "{false_alarms}");
    }
}

#[test]
fn more_treatments_share_the_significance_level() {
    let spec = arms(&[("control", 1, 0), ("low", 1, 0), ("high", 1, 0)]);
    let strict = Goal {
        power: 0.9,
        ..goal(0.04, Some(0.10))
    };
    let three = plan(&spec, None, strict, None).unwrap();
    // 3,333 or 3,334 of 10,000 buckets each: the variant with one more needs a few more actors.
    for arm in &three.arms {
        let per_variant = arm.needed.unwrap();
        assert!((62_400..62_450).contains(&per_variant), "{per_variant}");
    }
}

#[test]
fn the_planned_sample_detects_exactly_the_planned_change() {
    for weights in [[50, 50], [90, 10], [5, 95]] {
        for (baseline, lift) in [(0.001, 0.3), (0.04, 0.1), (0.5, 0.05), (0.9, 0.02)] {
            let spec = |n: &[u64]| arms(&[("a", weights[0], n[0]), ("b", weights[1], n[1])]);
            let size = plan(&spec(&[0, 0]), None, goal(baseline, Some(lift)), None).unwrap();
            let full = plan(&spec(&needed(&size)), None, goal(baseline, None), None).unwrap();
            let detectable = full.detectable_now.unwrap();
            assert!(
                (detectable / lift - 1.0).abs() < 0.01 && detectable <= lift,
                "{weights:?} {baseline} {lift}: {detectable}"
            );
        }
    }
}

#[test]
fn a_huge_change_still_needs_a_few_converting_actors_per_variant() {
    // The formula alone asks for 24 actors a variant, who hold 0.24 converting ones between them.
    let plan = plan(&arms(&EVEN), None, goal(0.01, Some(50.0)), None).unwrap();
    assert_eq!(needed(&plan), [500, 500]);
}

#[test]
fn too_few_actors_detect_nothing() {
    let spec = arms(&[("control", 50, 124), ("treatment", 50, 5_000)]);
    let few = plan(&spec, None, goal(0.04, None), None).unwrap();
    assert_eq!(few.detectable_now, None);
    let spec = arms(&[("control", 50, 125), ("treatment", 50, 5_000)]);
    let enough = plan(&spec, None, goal(0.04, None), None).unwrap();
    assert!(enough.detectable_now.is_some());
}

#[test]
fn days_left_wait_for_the_variant_that_is_furthest_behind() {
    // Even split, 39,475 each, 1,000 a day each: the control is complete, the treatment is not.
    let spec = arms(&[("control", 50, 40_000), ("treatment", 50, 29_475)]);
    let plan = plan(&spec, None, goal(0.04, Some(0.10)), Some(2_000.0)).unwrap();
    assert!((plan.days_left.unwrap() - 10.0).abs() < 1e-9);
}

#[test]
fn the_detectable_change_shrinks_as_actors_enrol() {
    let spec = arms(&[("control", 50, 2_000), ("treatment", 50, 2_000)]);
    let plan = plan(&spec, None, goal(0.04, None), Some(1_000.0)).unwrap();
    let mut last = plan.detectable_now.unwrap();
    assert_eq!(plan.detectable_later.len(), HORIZON_WEEKS.len());
    for (weeks, change) in &plan.detectable_later {
        let change = change.unwrap();
        assert!(change < last, "{weeks} weeks: {change} after {last}");
        last = change;
    }
    assert_eq!(plan.days_left, None, "nothing to wait for without a change");
}

#[test]
fn no_enrolment_means_no_time_estimate() {
    for rate in [None, Some(0.0)] {
        let plan = plan(&arms(&EVEN), None, goal(0.04, Some(0.1)), rate).unwrap();
        assert_eq!((plan.per_day, plan.days_left), (None, None));
        assert!(plan.detectable_later.is_empty());
    }
}

#[test]
fn the_control_is_named_control_or_first_or_chosen() {
    let control = |spec: &[(&str, u32, u64)], chosen| {
        plan(&arms(spec), chosen, goal(0.04, None), None).map(|p| p.control)
    };
    let named = [("new", 50, 0), ("control", 50, 0)];
    assert_eq!(control(&named, None).unwrap(), "control");
    assert_eq!(control(&named, Some("new")).unwrap(), "new");
    // A variant that receives nobody cannot be compared with.
    let off = [("control", 0, 0), ("old", 50, 0), ("new", 50, 0)];
    assert_eq!(control(&off, None).unwrap(), "old");
    assert_eq!(
        control(&off, Some("control")),
        Err(PlanError::NoControl("control".to_owned()))
    );
    assert_eq!(control(&[("only", 1, 0)], None), Err(PlanError::NoSplit));
}

#[test]
fn a_change_past_every_actor_is_refused() {
    let err = plan(&arms(&EVEN), None, goal(0.6, Some(0.7)), None).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("70%") && text.contains("60%"), "{text}");
}

#[test]
fn percentages_keep_three_significant_digits() {
    for (share, text) in [
        (0.04, "4%"),
        (0.044, "4.4%"),
        (0.12345, "12.3%"),
        (0.000_123_4, "0.0123%"),
        (1.5, "150%"),
        (0.0, "0%"),
    ] {
        assert_eq!(percent(share), text);
    }
}

#[test]
fn waits_are_rounded_up() {
    assert_eq!(days(0.2), "about a day");
    assert_eq!(days(27.1), "about 28 days");
    assert_eq!(days(3_650.0), "about 10 years");
}

#[test]
fn the_text_report_answers_how_many_and_how_long() {
    let spec = arms(&[("control", 50, 12_000), ("treatment", 50, 11_475)]);
    let plan = plan(&spec, None, goal(0.04, Some(0.10)), Some(2_000.0)).unwrap();
    let text = render_text("checkout_v2", "from --per-day", &plan);
    for part in [
        "Experiment plan: checkout_v2",
        "a change of 10% (to 4.4%, or down to 3.6%)",
        "39475",
        "28000",
        "2000 new actors a day (from --per-day)",
        "Enough actors in about 28 days.",
        "in 1 week ",
        "in 8 weeks",
    ] {
        assert!(text.contains(part), "{part:?} is missing from:\n{text}");
    }
}

#[test]
fn the_text_report_says_when_the_sample_is_complete() {
    let spec = arms(&[
        ("control", 50, 40_000),
        ("treatment", 50, 40_000),
        ("off", 0, 9),
    ]);
    let plan = plan(&spec, None, goal(0.04, Some(0.10)), None).unwrap();
    let text = render_text("x", "the experiment is concluded", &plan);
    assert!(text.contains("✓ Enough actors have enrolled"), "{text}");
    assert!(
        text.contains("No time estimate: the experiment is concluded."),
        "{text}"
    );
    assert!(!text.contains("off"), "{text}");
}

#[test]
fn the_text_report_without_a_change_shows_only_what_is_detectable() {
    let spec = arms(&[("control", 1, 0), ("low", 1, 0), ("high", 1, 0)]);
    let plan = plan(&spec, None, goal(0.04, None), None).unwrap();
    let text = render_text("x", "none", &plan);
    assert!(!text.contains("needed"), "{text}");
    assert!(text.contains("none, too few actors"), "{text}");
    assert!(text.contains("shared by 2 treatments"), "{text}");
}

#[test]
fn the_json_report_uses_fractions() {
    let plan = plan(&arms(&EVEN), None, goal(0.04, Some(0.1)), Some(1_000.0)).unwrap();
    let json = render_json(Some("checkout_v2"), &plan);
    assert_eq!(json["experiment"], "checkout_v2");
    assert_eq!(json["detect"], 0.1);
    assert_eq!(json["variants"][0]["needed"], 39_475);
    assert_eq!(json["detectable_later"][0]["weeks"], 1);
    assert_eq!(json["detectable_now"], serde_json::Value::Null);
}

/// The example in `docs/guide/experiments.md`. The detectable changes were worked out outside this
/// code.
#[test]
fn the_guide_shows_what_the_command_prints() {
    let spec = arms(&[("control", 50, 12_000), ("treatment", 50, 12_000)]);
    let plan = plan(&spec, None, goal(0.04, Some(0.10)), Some(2_000.0)).unwrap();
    let text = render_text("checkout_v2", "measured over the last 7 days", &plan);
    let (example, _) = text.split_once("\n\n  Changes are relative").unwrap();
    let guide = include_str!("../../../../../docs/guide/experiments.md").replace("\r\n", "\n");
    assert!(guide.contains(example), "{text}");
    for change in ["18.5%", "14.6%", "12.4%", "9.93%", "7.58%"] {
        assert!(
            example.contains(change),
            "{change} is missing from:\n{text}"
        );
    }
}
