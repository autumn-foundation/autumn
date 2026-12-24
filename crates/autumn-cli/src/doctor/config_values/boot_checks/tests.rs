use autumn_web::config::RoleName;

use super::*;

fn config(profile: &str, toml: &str) -> AutumnConfig {
    let mut config: AutumnConfig = toml::from_str(toml).expect("config");
    config.profile = Some(profile.to_owned());
    config
}

/// The one refusal `toml` gives.
fn refusal(profile: &str, toml: &str) -> String {
    let findings = boot_findings(&config(profile, toml));
    assert_eq!(findings.doubtful, [""; 0], "{toml}");
    let [refusal] = findings.refused.as_slice() else {
        panic!("{toml}: {findings:?}");
    };
    refusal.clone()
}

fn assert_clean(profile: &str, toml: &str) {
    let findings = boot_findings(&config(profile, toml));
    assert_eq!(findings, BootFindings::default(), "{toml}");
}

#[test]
fn the_defaults_are_clean() {
    assert_clean("dev", "");
    assert_clean("prod", "");
}

#[test]
fn a_tenancy_source_without_its_trust_is_refused() {
    let toml = "[tenancy]\nenabled = true\nsource = \"header\"\n";
    assert!(refusal("dev", toml).contains("tenancy.header_trust"));
    // The CLI cannot verify a token. The app can.
    assert_clean("dev", "[tenancy]\nenabled = true\nsource = \"jwt\"\n");
}

#[test]
fn a_vapid_key_that_does_not_load_is_refused() {
    let toml = "[push]\nprivate_key = \"nope\"\nsubject = \"mailto:a@example.com\"\n";
    assert!(refusal("dev", toml).starts_with("[push]: "));
}

#[test]
fn a_weak_previous_secret_is_refused_in_production() {
    let good = "x9KfQ2mZ7LwP4tVb8NcR1dHy6GsJ3aUe5TqXoWiM";
    let toml =
        format!("[security.signing_secret]\nprevious_secrets = [\"{good}\", \"short-one\"]\n");
    let refusal = refusal("prod", &toml);
    assert!(refusal.contains("previous_secrets[1]"), "{refusal}");
    assert!(!refusal.contains("short-one"), "{refusal}");
    assert_clean("dev", &toml);
}

#[test]
fn in_memory_idempotency_is_refused_in_production() {
    let toml = "[idempotency]\nenabled = true\n";
    assert!(refusal("prod", toml).contains("allow_memory_in_production"));
    assert_clean("dev", toml);
    assert_clean(
        "prod",
        &format!("{toml}allow_memory_in_production = true\n"),
    );
    assert_clean("prod", "[idempotency]\nenabled = false\n");
}

#[test]
fn redis_idempotency_needs_a_url() {
    let toml = "[idempotency]\nenabled = true\nbackend = \"redis\"\n";
    assert!(refusal("dev", toml).contains("idempotency.redis.url"));
    let with_url = |url: &str| format!("{toml}[idempotency.redis]\nurl = \"{url}\"\n");
    assert_clean("dev", &with_url("redis://localhost"));
    assert!(refusal("dev", &with_url("localhost")).starts_with("idempotency.redis.url"));
}

#[test]
fn an_in_memory_submit_token_is_refused_in_production_when_asked_for() {
    let toml = "[security.submit_token]\nbackend = \"memory\"\n";
    assert!(refusal("prod", toml).contains("security.submit_token.backend"));
    assert_clean("dev", toml);
    assert_clean("prod", &format!("{toml}enabled = false\n"));
}

/// Submit tokens are on by default, so they open the store alone.
#[test]
fn a_submit_token_store_needs_its_connection_too() {
    let inherited = "[idempotency]\nbackend = \"redis\"\n";
    assert!(refusal("dev", inherited).starts_with("idempotency.backend"));
    let own = "[security.submit_token]\nbackend = \"redis\"\n";
    assert!(refusal("dev", own).starts_with("security.submit_token.backend"));

    let off = "[security.submit_token]\nenabled = false\n";
    assert_clean("dev", &format!("{inherited}{off}"));
    let elsewhere = "[security.submit_token]\nbackend = \"memory\"\n";
    assert_clean("dev", &format!("{inherited}{elsewhere}"));
}

#[test]
fn an_idempotency_database_that_is_not_there_is_doubtful() {
    let toml = "[idempotency]\nenabled = true\nbackend = \"database\"\n";
    let findings = boot_findings(&config("dev", toml));
    assert_eq!(findings.refused, [""; 0]);
    assert_eq!(findings.doubtful.len(), 1, "{findings:?}");
    let database = "[database]\nurl = \"postgres://localhost/app\"\n";
    assert_clean("dev", &format!("{toml}{database}"));
}

/// A worker mounts no app route, so it never opens these stores.
#[test]
fn a_worker_is_not_judged_on_the_stores_of_requests() {
    let worker = "role = \"worker\"\n[jobs]\nbackend = \"redis\"\n";
    for toml in [
        "[security.submit_token]\nbackend = \"memory\"\n",
        "[security.submit_token]\nbackend = \"redis\"\n",
        "[idempotency]\nbackend = \"redis\"\n",
        "[idempotency]\nenabled = true\nbackend = \"database\"\n",
    ] {
        assert_ne!(
            boot_findings(&config("prod", toml)),
            BootFindings::default()
        );
        assert_clean("prod", &format!("{worker}{toml}"));
    }
    // Boot checks `[idempotency]` itself in every role.
    let on = format!("{worker}[idempotency]\nenabled = true\n");
    assert!(refusal("prod", &on).starts_with("idempotency.backend"));
    let redis = format!("{on}backend = \"redis\"\n");
    assert!(refusal("prod", &redis).contains("idempotency.redis.url"));
    // It does not parse the URL there.
    let malformed = format!("{redis}[idempotency.redis]\nurl = \"localhost\"\n");
    assert_clean("prod", &malformed);
}

#[test]
fn a_probe_path_axum_cannot_mount_is_refused() {
    for (toml, key) in [
        ("path = \"health\"", "health.path"),
        ("live_path = \"\"", "health.live_path"),
        ("ready_path = \"/{x\"", "health.ready_path"),
    ] {
        let refusal = refusal("dev", &format!("[health]\n{toml}\n"));
        assert!(refusal.starts_with(key), "{refusal}");
    }
    assert_clean("dev", "[health]\npath = \"/up\"\nlive_path = \"/up\"\n");
    assert_clean("dev", "[health]\nenabled = false\npath = \"health\"\n");
}

#[test]
fn an_actuator_prefix_must_mount_beside_the_probes() {
    for prefix in ["/{x", "/", " "] {
        let toml = format!("[actuator]\nprefix = \"{prefix}\"\n");
        let refusal = refusal("dev", &toml);
        assert!(refusal.starts_with("actuator.prefix"), "{refusal}");
    }
    for prefix in ["ops", "/ops", "/ops/"] {
        assert_eq!(actuator_prefix(prefix), "/ops");
        assert_clean("dev", &format!("[actuator]\nprefix = \"{prefix}\"\n"));
    }
    assert_clean(
        "dev",
        "[actuator]\nprefix = \"/\"\n[health]\nenabled = false\n",
    );
}

#[test]
fn a_probe_cannot_take_the_path_of_an_actuator_endpoint() {
    let probe = |path: &str, actuator: &str| {
        format!("[health]\nready_path = \"{path}\"\n[actuator]\n{actuator}\n")
    };
    for (path, actuator) in [
        ("/actuator/info", ""),
        ("/actuator/prometheus", ""),
        ("/ops/metrics", "prefix = \"ops\""),
        ("/actuator/env", "sensitive = true"),
    ] {
        let refusal = refusal("dev", &probe(path, actuator));
        assert!(refusal.starts_with("health.ready_path"), "{refusal}");
    }
    for (path, actuator) in [
        ("/actuator/ready", ""),
        ("/actuatorinfo", ""),
        ("/actuator/prometheus", "prometheus = false"),
        ("/actuator/env", "sensitive = false"),
        ("/actuator/info", "prefix = \"ops\""),
    ] {
        assert_clean("dev", &probe(path, actuator));
    }
}

#[test]
fn a_store_the_app_can_replace_is_doubtful() {
    for (profile, toml, method) in [
        (
            "dev",
            "[session]\nbackend = \"redis\"\n",
            "with_session_store",
        ),
        ("dev", "[storage]\nbackend = \"s3\"\n", "with_blob_store"),
        (
            "prod",
            "[storage]\nbackend = \"local\"\n",
            "with_blob_store",
        ),
    ] {
        let findings = boot_findings(&config(profile, toml));
        assert_eq!(findings.refused, [""; 0], "{toml}");
        assert_eq!(findings.doubtful.len(), 1, "{toml}");
        assert!(findings.doubtful[0].contains(method), "{findings:?}");
    }
}

#[test]
fn a_jobs_backend_boot_does_not_know_is_doubtful() {
    for name in ["postgresql", "Postgres", ""] {
        let toml = format!("[jobs]\nbackend = \"{name}\"\n");
        let findings = boot_findings(&config("dev", &toml));
        assert_eq!(findings.refused, [""; 0]);
        assert_eq!(findings.doubtful.len(), 1, "{name}");
        assert!(
            findings.doubtful[0].contains(&format!("jobs.backend = {name:?}")),
            "{findings:?}"
        );
    }
    for name in JOBS_BACKENDS {
        assert_clean("dev", &format!("[jobs]\nbackend = \"{name}\"\n"));
    }
    // Boot stops there, and another row reports it.
    let mut split = config("dev", "[jobs]\nbackend = \"postgresql\"\n");
    split.role = RoleName::from(ProcessRole::Web);
    assert_eq!(boot_findings(&split), BootFindings::default());
}
