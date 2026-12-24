//! `autumn doctor` reports the config values that boot refuses or ignores, and
//! tests the port that boot binds.
//!
//! The config check starts the `autumn` binary to load the config, so it needs the
//! real binary.

use std::path::Path;
use std::process::Command;

/// Run doctor in `dir` and return its `config_values` row as
/// `(status, detail)`, plus everything it wrote to stderr.
fn config_values(dir: &Path, env: &[(&str, &str)]) -> (String, String, String) {
    doctor_row(dir, env, "config_values")
}

/// Run doctor in `dir` and return the row of the check `name`.
fn doctor_row(dir: &Path, env: &[(&str, &str)], name: &str) -> (String, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command.args(["doctor", "--json"]).current_dir(dir);
    for (key, _) in std::env::vars().filter(|(key, _)| key.starts_with("AUTUMN_")) {
        command.env_remove(key);
    }
    let output = command
        .envs(env.iter().copied())
        .output()
        .expect("run autumn doctor");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("doctor --json: {e}\n{stdout}"));
    let row = report["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == name)
        .unwrap_or_else(|| panic!("no {name} row\n{stdout}"));
    let text = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
    (
        text("status"),
        text("detail"),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (name, content) in files {
        std::fs::write(dir.path().join(name), content).expect("write");
    }
    dir
}

const BAD_KEY_EXCHANGE: &str = "[server.tls]\nkey_exchange = \"classical\"\n";

#[test]
fn a_value_boot_refuses_fails() {
    let dir = project(&[("autumn.toml", BAD_KEY_EXCHANGE)]);
    let (status, detail, _) = config_values(dir.path(), &[]);
    assert_eq!(status, "fail", "{detail}");
    assert!(detail.contains("server.tls.key_exchange"), "{detail}");
    assert!(detail.contains("classical"), "{detail}");
    assert!(!detail.contains('\n'), "{detail}");
}

#[test]
fn a_bad_value_in_another_profile_fails_before_the_deploy() {
    let inline = "[profile.prod.server]\nport = \"http\"\n";
    let files = [
        project(&[("autumn.toml", inline)]),
        project(&[
            ("autumn.toml", ""),
            ("autumn-prod.toml", "[server]\nport = \"http\"\n"),
        ]),
    ];
    for dir in &files {
        let (status, detail, _) = config_values(dir.path(), &[]);
        assert_eq!(status, "fail", "{detail}");
        assert!(detail.contains("profile prod"), "{detail}");
        assert!(detail.contains("server.port"), "{detail}");
    }
}

/// The loader reads the file whose spelling the operator selected.
#[test]
fn a_good_file_does_not_hide_a_bad_one_for_the_same_profile() {
    let good = "[server]\nport = 3000\n";
    let bad = "[server]\nport = \"http\"\n";
    for (good_name, bad_name) in [
        ("autumn-prod.toml", "autumn-production.toml"),
        ("autumn-production.toml", "autumn-prod.toml"),
        ("autumn-dev.toml", "autumn-development.toml"),
    ] {
        let dir = project(&[("autumn.toml", ""), (good_name, good), (bad_name, bad)]);
        for env in [
            &[][..],
            &[("AUTUMN_ENV", "prod")],
            &[("AUTUMN_ENV", "production")],
        ] {
            let (status, detail, _) = config_values(dir.path(), env);
            assert_eq!(status, "fail", "{bad_name} under {env:?}: {detail}");
        }
    }
}

/// Without `AUTUMN_ENV`, `AUTUMN_IS_DEBUG=0` selects `prod`. The dev profile
/// is then another profile, and its files still count.
#[test]
fn a_release_build_marker_selects_prod() {
    let dir = project(&[("autumn.toml", "[profile.dev.server]\nport = \"http\"\n")]);
    let (status, detail, _) = config_values(dir.path(), &[("AUTUMN_IS_DEBUG", "0")]);
    assert_eq!(status, "fail", "{detail}");
    assert!(detail.contains("profile dev"), "{detail}");

    let dir = project(&[("autumn.toml", "")]);
    let (_, detail, _) = config_values(dir.path(), &[("AUTUMN_IS_DEBUG", "0")]);
    assert_eq!(detail, "boot accepts the values (prod)");
}

#[test]
fn a_semantic_error_counts_for_the_active_profile_only() {
    // Read under dev, then under the profile that sets it.
    let dir = project(&[(
        "autumn.toml",
        "[profile.prod.metrics]\nmax_series_per_metric = 0\n",
    )]);
    let (status, detail, _) = config_values(dir.path(), &[]);
    assert_eq!(status, "pass", "{detail}");
    let (status, detail, _) = config_values(dir.path(), &[("AUTUMN_ENV", "production")]);
    assert_eq!(status, "fail", "{detail}");
}

#[test]
fn an_environment_value_boot_ignores_warns() {
    let dir = project(&[("autumn.toml", "")]);
    // One key per way the loader reads a value: the shared parser and a
    // hand-written match.
    for (key, value) in [
        ("AUTUMN_SERVER__PORT", "80a"),
        ("AUTUMN_CACHE__BACKEND", "memcached"),
    ] {
        let (status, detail, _) = config_values(dir.path(), &[(key, value)]);
        assert_eq!(status, "warn", "{key}: {detail}");
        assert!(detail.contains(key) && detail.contains(value), "{detail}");
    }
}

/// Boot refuses a security value it cannot read (#4065).
#[test]
fn an_unreadable_environment_security_value_fails() {
    let dir = project(&[("autumn.toml", "")]);
    for (key, value) in [
        ("AUTUMN_SERVER__TLS__KEY_EXCHANGE", "post-quantum-only"),
        ("AUTUMN_SESSION__BACKEND", "memcached"),
        ("AUTUMN_SECURITY__TRUSTED_PROXIES__TRUSTED_HOPS", "one"),
        ("AUTUMN_SECURITY__FORBIDDEN_RESPONSE", "418"),
        ("AUTUMN_BOT_PROTECTION__PROVIDER", "recaptcha"),
    ] {
        let (status, detail, _) = config_values(dir.path(), &[(key, value)]);
        assert_eq!(status, "fail", "{key}: {detail}");
        assert!(detail.contains(key) && detail.contains(value), "{detail}");
    }
}

/// A misspelt job backend must not pass: the default queue is in memory (#4199).
#[test]
fn a_misspelt_jobs_backend_fails() {
    let misspelt = "[jobs]\nbackend = \"postgresql\"\n";
    let dir = project(&[("autumn.toml", misspelt)]);
    let (status, detail, _) = config_values(dir.path(), &[]);
    assert_eq!(status, "fail", "{detail}");
    assert!(detail.contains("postgresql"), "{detail}");

    // Another profile's file is graded too.
    let dir = project(&[("autumn.toml", ""), ("autumn-prod.toml", misspelt)]);
    let (status, detail, _) = config_values(dir.path(), &[]);
    assert_eq!(status, "fail", "{detail}");

    let dir = project(&[("autumn.toml", "")]);
    let (status, detail, _) = config_values(dir.path(), &[("AUTUMN_JOBS__BACKEND", "postgresql")]);
    assert_eq!(status, "fail", "{detail}");
    assert!(detail.contains("AUTUMN_JOBS__BACKEND"), "{detail}");
    let (status, detail, _) = config_values(dir.path(), &[("AUTUMN_JOBS__BACKEND", "")]);
    assert_eq!(status, "warn", "{detail}");
}

#[test]
fn a_dotenv_value_is_read_too() {
    let dir = project(&[
        ("autumn.toml", ""),
        (
            ".env",
            "AUTUMN_SERVER__STRICT_CONFIG_ENFORCE_ALL=1\nAUTUMN_LOG__FORMAT=xml\n",
        ),
    ]);
    let (status, detail, _) = config_values(dir.path(), &[]);
    assert_eq!(status, "warn", "{detail}");
    assert!(detail.contains("AUTUMN_LOG__FORMAT"), "{detail}");
}

#[test]
fn a_plugin_section_and_an_unknown_key_are_not_this_checks_business() {
    let dir = project(&[(
        "autumn.toml",
        "[media]\nroom = 1\n[server]\nprot = 1\nstrict_config = true\n",
    )]);
    let (status, detail, _) = config_values(dir.path(), &[]);
    assert_eq!(status, "pass", "{detail}");
}

/// Production needs a secret and a host list. These two are good.
const PROD: &str = "[security.trusted_hosts]\nhosts = [\"example.com\"]\n\
                    [security.signing_secret]\n\
                    secret = \"x9KfQ2mZ7LwP4tVb8NcR1dHy6GsJ3aUe5TqXoWiM\"\n";

/// The loader accepts these values. The app stops on them before it serves.
#[test]
fn a_value_that_loads_and_then_stops_the_boot_fails() {
    for (profile, toml, named) in [
        (
            "dev",
            "[tenancy]\nenabled = true\nsource = \"header\"\n",
            "tenancy.header_trust",
        ),
        (
            "dev",
            "[push]\nprivate_key = \"nope\"\nsubject = \"mailto:a@example.com\"\n",
            "VAPID",
        ),
        ("dev", "[health]\npath = \"health\"\n", "health.path"),
        (
            "prod",
            "[idempotency]\nenabled = true\n",
            "idempotency.backend",
        ),
        // Continues the `[security.signing_secret]` table that ends `PROD`.
        (
            "prod",
            "previous_secrets = [\"short\"]\n",
            "previous_secrets[0]",
        ),
    ] {
        let dir = project(&[("autumn.toml", &format!("{PROD}{toml}"))]);
        let (status, detail, _) = config_values(dir.path(), &[("AUTUMN_ENV", profile)]);
        assert_eq!(status, "fail", "{toml}: {detail}");
        assert!(detail.contains(named), "{named}: {detail}");
    }
}

/// The app's code or a plugin can replace the session store, so this is not
/// a certain refusal.
#[test]
fn a_value_boot_does_not_use_as_written_warns() {
    for (toml, named) in [
        ("[session]\nbackend = \"redis\"\n", "session.redis.url"),
        ("[jobs]\nbackend = \"postgresql\"\n", "postgresql"),
    ] {
        let dir = project(&[("autumn.toml", toml)]);
        let (status, detail, _) = config_values(dir.path(), &[]);
        assert_eq!(status, "warn", "{toml}: {detail}");
        assert!(detail.contains(named), "{named}: {detail}");
    }
}

/// Every example boots, so none of them may fail or warn.
#[test]
fn the_examples_pass() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let mut seen = 0;
    for entry in std::fs::read_dir(&examples).expect("examples") {
        let dir = entry.expect("entry").path();
        if dir.join("autumn.toml").is_file() {
            let (status, detail, _) = config_values(&dir, &[]);
            assert_eq!(status, "pass", "{}: {detail}", dir.display());
            seen += 1;
        }
    }
    assert!(seen > 5, "only {seen} examples found");
}

/// Each source of `server.port` that boot reads also sets the port that
/// `port_bindable` tests. The last source in the list wins at boot.
#[test]
fn port_bindable_tests_the_port_that_boot_binds() {
    let base = "[server]\nport = 41711\n";
    let section = format!("{base}[profile.dev.server]\nport = 41712\n");
    let file = ("autumn-dev.toml", "[server]\nport = 41713\n");
    let dotenv = (".env", "AUTUMN_SERVER__PORT=41714\n");
    let env = [("AUTUMN_ENV", "dev"), ("AUTUMN_SERVER__PORT", "41715")];
    for (files, env, port) in [
        (&[("autumn.toml", base)][..], &env[..1], 41711),
        (&[("autumn.toml", section.as_str())], &env[..1], 41712),
        (&[("autumn.toml", section.as_str()), file], &env[..1], 41713),
        (&[("autumn.toml", base), file, dotenv], &env[..1], 41714),
        (&[("autumn.toml", base), file, dotenv], &env[..], 41715),
    ] {
        let dir = project(files);
        let (_, detail, _) = doctor_row(dir.path(), env, "port_bindable");
        assert!(detail.starts_with(&format!("port {port} ")), "{detail}");
    }
}
