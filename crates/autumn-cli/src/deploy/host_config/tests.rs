use super::*;

fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

const DB: &str = "postgres://app@db/shop";

#[test]
fn a_setting_that_reaches_the_host_is_not_listed() {
    let sent = vars(&[
        ("AUTUMN_ENV", "prod"),
        ("AUTUMN_SECURITY__SIGNING_SECRET", "s3cret"),
        ("AUTUMN_DATABASE__URL", DB),
    ]);
    let local = vars(&[
        ("AUTUMN_SECURITY__SIGNING_SECRET", "s3cret"),
        // Sent under the name `AUTUMN_DATABASE__URL`.
        ("AUTUMN_DATABASE__PRIMARY_URL", DB),
        ("DATABASE_URL", DB),
        // The unit sets both.
        ("AUTUMN_SERVER__HOST", "0.0.0.0"),
        ("AUTUMN_SERVER__PORT", "8080"),
        // For this CLI.
        ("AUTUMN_DEPLOY__HOST", "203.0.113.10"),
        ("AUTUMN_DOTENV", "1"),
        // A placeholder.
        ("SMTP_PASSWORD", " "),
    ]);
    assert_eq!(settings_not_sent(&local, &sent, false), names(&[]));
}

#[test]
fn a_setting_that_stays_here_is_listed_by_name() {
    let sent = vars(&[
        ("AUTUMN_ENV", "prod"),
        ("AUTUMN_SECURITY__SIGNING_SECRET", "s3cret"),
        ("AUTUMN_DATABASE__URL", DB),
    ]);
    let local = vars(&[
        (
            "AUTUMN_DATABASE__REPLICA_URL",
            "postgres://app@replica/shop",
        ),
        ("STRIPE_KEY", "sk_live_1"),
        // Another setting with the text of one that is sent.
        ("AUTUMN_TELEMETRY__ENVIRONMENT", "prod"),
        ("AUTUMN_TENANCY__JWT_SECRET", "s3cret"),
        ("AUTUMN_JOBS__URL", DB),
    ]);
    assert_eq!(
        settings_not_sent(&local, &sent, false),
        names(&[
            "AUTUMN_DATABASE__REPLICA_URL",
            "AUTUMN_JOBS__URL",
            "AUTUMN_TELEMETRY__ENVIRONMENT",
            "AUTUMN_TENANCY__JWT_SECRET",
            "STRIPE_KEY",
        ])
    );
}

/// The role file of a group host carries the role.
#[test]
fn a_local_role_is_listed_only_without_groups() {
    let local = vars(&[("AUTUMN_ROLE", "worker")]);
    let sent = vars(&[]);
    assert_eq!(settings_not_sent(&local, &sent, false), ["AUTUMN_ROLE"]);
    assert_eq!(settings_not_sent(&local, &sent, true), names(&[]));
}

#[test]
fn the_shell_adds_settings_only_and_wins_over_dotenv() {
    let dotenv = vec![
        ("STRIPE_KEY".to_owned(), "from file".to_owned()),
        ("AUTUMN_MAIL__FROM".to_owned(), "a@a.test".to_owned()),
    ];
    let shell = vars(&[
        ("STRIPE_KEY", "from shell"),
        ("AUTUMN_CORS__ALLOWED_ORIGINS", "https://a.test"),
        ("AUTUMN_MASTER_KEY", "00"),
        ("AUTUMN_ENV", "dev"),
        ("EDITOR", "vi"),
    ]);
    assert_eq!(
        merge_local(dotenv, shell),
        vars(&[
            ("STRIPE_KEY", "from shell"),
            ("AUTUMN_MAIL__FROM", "a@a.test"),
            ("AUTUMN_CORS__ALLOWED_ORIGINS", "https://a.test"),
            ("AUTUMN_MASTER_KEY", "00"),
        ])
    );
}

/// A database URL has `=` in its query.
#[test]
fn an_env_file_value_keeps_its_equals_signs() {
    let file =
        Secret::new("AUTUMN_ENV=prod\nAUTUMN_DATABASE__URL=postgres://db/x?sslmode=require\n");
    assert_eq!(
        env_file_vars(&file),
        vars(&[
            ("AUTUMN_ENV", "prod"),
            ("AUTUMN_DATABASE__URL", "postgres://db/x?sslmode=require"),
        ])
    );
}

#[test]
fn the_row_passes_or_warns_and_never_blocks() {
    let missing = names(&["STRIPE_KEY"]);
    let problems = || Ok(names(&["no Redis URL", "no store"]));
    assert!(grade(&[], Ok(Vec::new())).passed);
    for (not_sent, problems, expected) in [
        (
            &missing[..],
            Ok(Vec::new()),
            "the deploy does not send STRIPE_KEY",
        ),
        (
            &[][..],
            problems(),
            "with only what the deploy sends, the app stops at boot: no Redis URL; no store",
        ),
        (
            &missing[..],
            problems(),
            "with only what the deploy sends, the app stops at boot: no Redis URL; no store; \
             the deploy does not send STRIPE_KEY",
        ),
        (
            &missing[..],
            Err("disk full".to_owned()),
            "could not load the config as the host does: disk full",
        ),
    ] {
        let check = grade(not_sent, problems);
        assert_eq!(check.detail, expected);
        assert!(!check.passed && !check.blocking(), "{check:?}");
    }
}
