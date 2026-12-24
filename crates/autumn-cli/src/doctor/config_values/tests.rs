use super::*;

fn load(profile: &str, active: bool, error: Option<(LoadErrorKind, &str)>) -> ProfileLoad {
    ProfileLoad {
        profile: profile.to_owned(),
        active,
        error: error.map(|(kind, message)| LoadError {
            kind,
            message: message.to_owned(),
        }),
        refused: Vec::new(),
        doubtful: Vec::new(),
        ignored: Vec::new(),
    }
}

#[test]
fn a_clean_load_passes_and_names_the_profiles() {
    let result = grade_config_values(&[load("dev", true, None), load("prod", false, None)]);
    assert_eq!(result.status, CheckStatus::Pass);
    assert_eq!(
        result.detail.as_deref(),
        Some("boot accepts the values (dev, prod)")
    );
}

#[test]
fn a_value_the_active_profile_refuses_fails() {
    for kind in [LoadErrorKind::File, LoadErrorKind::Validation] {
        let result = grade_config_values(&[load("dev", true, Some((kind, "bad value")))]);
        assert_eq!(result.status, CheckStatus::Fail, "{kind:?}");
        assert_eq!(result.detail.as_deref(), Some("profile dev: bad value"));
        assert!(result.hint.is_some());
    }
}

#[test]
fn another_profile_fails_on_its_files_only() {
    let file = load("prod", false, Some((LoadErrorKind::File, "bad type")));
    let result = grade_config_values(&[load("dev", true, None), file]);
    assert_eq!(result.status, CheckStatus::Fail);
    assert_eq!(result.detail.as_deref(), Some("profile prod: bad type"));

    // Production secrets are not on a developer's machine.
    for kind in [LoadErrorKind::Validation, LoadErrorKind::Credentials] {
        let missing_secret = load("prod", false, Some((kind, "no secret")));
        let result = grade_config_values(&[load("dev", true, None), missing_secret]);
        assert_eq!(result.status, CheckStatus::Pass, "{kind:?}");
    }
}

#[test]
fn closed_credentials_warn() {
    let result = grade_config_values(&[load(
        "prod",
        true,
        Some((LoadErrorKind::Credentials, "no master key")),
    )]);
    assert_eq!(result.status, CheckStatus::Warn);
    assert!(
        result
            .hint
            .is_some_and(|hint| hint.contains("AUTUMN_MASTER_KEY"))
    );
}

#[test]
fn a_dropped_environment_value_warns_for_the_active_profile_only() {
    let mut active = load("dev", true, None);
    active.ignored = vec!["AUTUMN_A=\"x\" is not valid, ignoring".to_owned()];
    let mut other = load("prod", false, None);
    other.ignored = active.ignored.clone();

    let result = grade_config_values(&[active, other]);
    assert_eq!(result.status, CheckStatus::Warn);
    assert_eq!(
        result.detail.as_deref(),
        Some("AUTUMN_A=\"x\" is not valid, ignoring")
    );
}

#[test]
fn a_refusal_and_a_dropped_value_are_both_named_and_fail() {
    let mut active = load("dev", true, Some((LoadErrorKind::Validation, "refused")));
    active.ignored = vec!["AUTUMN_A=\"x\" is not valid, ignoring".to_owned()];
    let result = grade_config_values(&[active]);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.expect("detail");
    assert!(
        detail.contains("refused") && detail.contains("AUTUMN_A"),
        "{detail}"
    );
}

#[test]
fn a_value_that_loads_and_stops_the_boot_fails_for_the_active_profile() {
    let mut refused = load("dev", true, None);
    refused.refused = vec!["bad path".to_owned(), "bad key".to_owned()];
    refused.doubtful = vec!["bad store".to_owned()];
    let result = grade_config_values(&[refused]);
    assert_eq!(result.status, CheckStatus::Fail);
    assert_eq!(
        result.detail.as_deref(),
        Some("profile dev: bad path; profile dev: bad key; bad store")
    );

    let mut other = load("prod", false, None);
    other.refused = vec!["bad path".to_owned()];
    other.doubtful = vec!["bad store".to_owned()];
    let result = grade_config_values(&[load("dev", true, None), other]);
    assert_eq!(result.status, CheckStatus::Pass);
}

#[test]
fn a_value_boot_does_not_use_as_written_warns() {
    let mut doubtful = load("dev", true, None);
    doubtful.doubtful = vec!["bad store".to_owned()];
    let result = grade_config_values(&[doubtful]);
    assert_eq!(result.status, CheckStatus::Warn);
    assert_eq!(result.detail.as_deref(), Some("bad store"));
}

#[test]
fn only_the_lines_about_dropped_values_are_kept() {
    let stderr = "Warning: AUTUMN_SERVER__PORT=\"80a\" is not valid, ignoring\n\
                  ignoring invalid AUTUMN_SECURITY__FORBIDDEN_RESPONSE=\"x\": no\n\
                  Warning: deprecated configuration key `a.b` is still honored\n\
                  Warning: ignoring deeper values.\n";
    assert_eq!(
        ignored_values(stderr),
        [
            "AUTUMN_SERVER__PORT=\"80a\" is not valid, ignoring",
            "ignoring invalid AUTUMN_SECURITY__FORBIDDEN_RESPONSE=\"x\": no",
        ]
    );
}

#[test]
fn profiles_come_from_sections_and_files_under_one_name() {
    let base: toml::Table = toml::from_str(
        "[server]\nport = 1\n[profile.production.server]\nport = 2\n[profile.qa.server]\nport = 3",
    )
    .expect("toml");
    let profiles = declared_profiles(&base, ["prod".to_owned(), "docker".to_owned()]);
    assert_eq!(
        profiles.into_iter().collect::<Vec<_>>(),
        ["docker", "prod", "qa"]
    );
}

#[test]
fn two_files_for_one_profile_are_two_loads() {
    let files = ["prod", "production"].map(str::to_owned);
    let both = declared_profiles(&toml::Table::new(), files);
    assert_eq!(both.iter().collect::<Vec<_>>(), ["prod", "production"]);
    assert_eq!(active_profile(&both, "prod", "Production"), "production");
    assert_eq!(active_profile(&both, "prod", "prod"), "prod");

    let one = declared_profiles(&toml::Table::new(), ["production".to_owned()]);
    assert_eq!(one.iter().collect::<Vec<_>>(), ["prod"]);
    assert_eq!(active_profile(&one, "prod", "production"), "prod");
}
