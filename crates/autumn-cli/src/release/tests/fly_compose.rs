//! The `fly` and `docker-compose` targets.

use super::*;

// ── --target=fly ──────────────────────────────────────────────────────────

#[test]
fn fly_target_creates_fly_toml() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Fly, InWeb).unwrap();
    assert!(
        dir.join("fly.toml").is_file(),
        "fly.toml must be created for --target=fly"
    );
}

#[test]
fn fly_toml_references_dockerfile() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Fly, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("fly.toml")).unwrap();
    assert!(
        content.contains("Dockerfile"),
        "fly.toml must reference the Dockerfile"
    );
}

#[test]
fn fly_toml_has_app_name() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-blog");
    init(&dir, "my-blog", false, Target::Fly, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("fly.toml")).unwrap();
    assert!(
        content.contains("my-blog"),
        "fly.toml must contain the app name"
    );
    assert!(
        !content.contains("{{project_name}}"),
        "fly.toml must not contain unsubstituted placeholders"
    );
}

#[test]
fn fly_toml_has_liveness_probe() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Fly, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("fly.toml")).unwrap();
    assert!(
        content.contains("path") && content.contains("/live"),
        "fly.toml must wire /live as the liveness health check"
    );
}

#[test]
fn fly_toml_has_readiness_probe() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Fly, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("fly.toml")).unwrap();
    assert!(
        content.contains("path") && content.contains("/ready"),
        "fly.toml must wire /ready as the readiness check so Fly stops routing \
             traffic before the listener closes during graceful shutdown"
    );
}

#[test]
fn fly_toml_has_kill_timeout() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Fly, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("fly.toml")).unwrap();
    assert!(
        content.contains("kill_timeout"),
        "fly.toml must set kill_timeout so Fly waits at least \
             prestop_grace_secs + shutdown_timeout_secs before sending SIGKILL"
    );
    assert!(
        content.contains("kill_signal"),
        "fly.toml must set kill_signal = \"SIGTERM\" so Autumn receives the expected signal"
    );
}

#[test]
fn fly_toml_has_metrics_endpoint() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Fly, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("fly.toml")).unwrap();
    assert!(
        content.contains("[metrics]"),
        "fly.toml must include a [metrics] section for Fly's Prometheus scraper"
    );
    assert!(
        content.contains("/actuator/prometheus"),
        "fly.toml [metrics] must point to /actuator/prometheus (Prometheus text format), \
             not /actuator/metrics (JSON)"
    );
}

#[test]
fn fly_toml_documents_deploy_release_command() {
    // release_command is commented out by default: autumn migrate exits non-zero
    // when no database URL is configured, which would break non-DB app deploys.
    // The template documents the opt-in pattern so DB users can uncomment it.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Fly, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("fly.toml")).unwrap();
    assert!(
        content.contains("autumn migrate"),
        "fly.toml must document the autumn migrate release command so DB users \
             can uncomment it"
    );
    assert!(
        content.contains("release_command"),
        "fly.toml must document release_command so DB users know where to uncomment"
    );
}

#[test]
fn default_target_does_not_create_fly_toml() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    assert!(
        !dir.join("fly.toml").exists(),
        "fly.toml must NOT be created for the default target"
    );
}

// ── --target=docker-compose ───────────────────────────────────────────────

#[test]
fn docker_compose_target_creates_docker_compose_yml() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::DockerCompose, InWeb).unwrap();
    assert!(
        dir.join("docker-compose.yml").is_file(),
        "docker-compose.yml must be created for --target=docker-compose"
    );
}

#[test]
fn docker_compose_has_app_service() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::DockerCompose, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("docker-compose.yml")).unwrap();
    assert!(
        content.contains("app:"),
        "docker-compose.yml must have an 'app' service"
    );
}

#[test]
fn docker_compose_has_postgres_service() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::DockerCompose, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("docker-compose.yml")).unwrap();
    assert!(
        content.contains("postgres") || content.contains("db:"),
        "docker-compose.yml must have a Postgres service"
    );
}

#[test]
fn docker_compose_app_depends_on_db() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::DockerCompose, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("docker-compose.yml")).unwrap();
    assert!(
        content.contains("depends_on"),
        "docker-compose.yml app service must depend_on the db"
    );
}

#[test]
fn docker_compose_app_requires_signing_secret_env() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::DockerCompose, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("docker-compose.yml")).unwrap();

    assert!(
        content.contains(
            r#"AUTUMN_SECURITY__SIGNING_SECRET: "${AUTUMN_SECURITY__SIGNING_SECRET:?set it first}""#
        ),
        "app service must pass the required production signing secret: {content}"
    );
}

#[test]
fn docker_compose_runs_one_shot_migration_before_app() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::DockerCompose, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("docker-compose.yml")).unwrap();

    assert!(
        content.contains("migrate:"),
        "docker-compose.yml must include a one-shot migration service"
    );
    assert!(
        content.contains("autumn migrate"),
        "migration service must run autumn migrate"
    );
    assert!(
        content.contains("condition: service_completed_successfully"),
        "app service must wait for the migration job to complete successfully"
    );
}

#[test]
fn docker_compose_substitutes_project_name() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-blog");
    init(&dir, "my-blog", false, Target::DockerCompose, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("docker-compose.yml")).unwrap();
    assert!(
        content.contains("my-blog"),
        "docker-compose.yml must substitute project name"
    );
    assert!(
        !content.contains("{{project_name}}"),
        "docker-compose.yml must not contain unsubstituted placeholders"
    );
}

#[test]
fn default_target_does_not_create_docker_compose() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    assert!(
        !dir.join("docker-compose.yml").exists(),
        "docker-compose.yml must NOT be created for the default target"
    );
}
