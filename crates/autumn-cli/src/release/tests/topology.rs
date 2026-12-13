//! Split workers, the workspace root, workflow discoverability, auto-migration and target parsing.

use super::*;

// ── --split-workers (opt-in split topology) ───────────────────────────────

#[test]
fn docker_compose_default_omits_worker_service() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::DockerCompose, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("docker-compose.yml")).unwrap();
    assert!(
        !content.contains("worker:"),
        "default docker-compose.yml must NOT scaffold a worker service: {content}"
    );
    assert!(
        !content.contains("AUTUMN_ROLE"),
        "default (combined) docker-compose.yml must not pin a process role: {content}"
    );
    assert!(
        !content.contains("{{"),
        "docker-compose.yml must not contain unsubstituted placeholders: {content}"
    );
}

#[test]
fn docker_compose_split_workers_emits_worker_service() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::DockerCompose, Split).unwrap();
    let content = fs::read_to_string(dir.join("docker-compose.yml")).unwrap();

    assert!(
        content.contains("worker:"),
        "--split-workers must scaffold a worker service: {content}"
    );
    assert_eq!(
        content.matches("build: .").count(),
        3,
        "app, worker, and migrate services must all build the same image: {content}"
    );
    assert!(
        content.contains("AUTUMN_ROLE: worker"),
        "worker service must run the worker role: {content}"
    );
    assert!(
        content.contains("AUTUMN_ROLE: web"),
        "app service must run the web role when split: {content}"
    );
    assert_eq!(
        content.matches("AUTUMN_JOBS__BACKEND: postgres").count(),
        2,
        "both app and worker must share the durable postgres jobs backend: {content}"
    );
    assert!(
        content.contains("condition: service_completed_successfully"),
        "worker must wait for the one-shot migration job: {content}"
    );
    assert!(
        content.contains(
            r#"AUTUMN_SECURITY__SIGNING_SECRET: "${AUTUMN_SECURITY__SIGNING_SECRET:?set it first}""#
        ),
        "worker must pass the required signing secret like the app service: {content}"
    );
    assert!(
        !content.contains("{{"),
        "split docker-compose.yml must not contain unsubstituted placeholders: {content}"
    );
    assert!(
        content.contains("my-app_prod"),
        "worker DB URL must substitute the project name: {content}"
    );
}

#[test]
fn split_workers_only_affects_docker_compose_output() {
    let default_dockerfile = render(templates::DOCKERFILE, "my-app", false, InWeb);
    let split_dockerfile = render(templates::DOCKERFILE, "my-app", false, Split);
    assert_eq!(
        default_dockerfile, split_dockerfile,
        "--split-workers must not change the Dockerfile"
    );
}

// ── workspace root error ──────────────────────────────────────────────────

#[test]
fn workspace_root_gives_actionable_hint() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"my-app\"]\n",
    )
    .unwrap();
    let err = read_project_name(&dir).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("workspace"),
        "error must mention workspace: {msg}"
    );
    assert!(
        msg.contains("member"),
        "error must hint to run from a member directory: {msg}"
    );
}

// ── nested workflow discoverability (git root vs. workspace member) ───────

#[test]
fn nested_workflow_relocation_warning_is_silent_at_the_git_root() {
    // At the git root the workflow lands where GitHub looks for it.
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    fs::create_dir_all(dir.join(".git")).unwrap();
    assert_eq!(
        nested_workflow_relocation_warning(&dir, ".github/workflows/azure-deploy.yml"),
        None
    );
}

#[test]
fn nested_workflow_relocation_warning_flags_a_nested_workspace_member() {
    // `autumn release init` runs from a workspace member, but GitHub only
    // reads workflows under the git root's .github/workflows/, so a
    // workflow written under a member would never fire.
    let tmp = TempDir::new().unwrap();
    let git_root = tmp.path().to_path_buf();
    fs::create_dir_all(git_root.join(".git")).unwrap();
    let member_dir = git_root.join("examples").join("blog");
    fs::create_dir_all(&member_dir).unwrap();

    let warning =
        nested_workflow_relocation_warning(&member_dir, ".github/workflows/azure-deploy.yml")
            .expect("a workflow nested under a workspace member must be flagged");
    assert!(
        warning.contains(&git_root.display().to_string()),
        "the warning must name the actual git root: {warning}"
    );
    assert!(
        warning.contains("working-directory: examples/blog"),
        "the warning must give the exact working-directory override needed so \
             the relocated workflow's docker build step still finds this crate's \
             Dockerfile: {warning}"
    );
    assert!(
        warning.contains("POSTURE_MANIFEST: examples/blog/security-posture.json")
            && !warning.contains("env:\n  POSTURE_MANIFEST"),
        "the warning must give the manifest path from the git root, because \
             `hashFiles` and `subject-path` ignore working-directory: {warning}"
    );
}

// ── auto-migration config ─────────────────────────────────────────────────

#[test]
fn production_config_disables_startup_migrations_by_default() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("autumn.production.toml.example")).unwrap();
    assert!(
        content.contains("auto_migrate_in_production = false"),
        "production config must leave web replicas out of migration ownership"
    );
    assert!(
        content.contains("primary_url"),
        "production config must name the primary/write database role"
    );
    assert!(
        content.contains("autumn migrate"),
        "production config must point operators at the one-shot migration command"
    );
}

// ── target parsing ────────────────────────────────────────────────────────

#[test]
fn parse_target_fly() {
    assert_eq!("fly".parse::<Target>().unwrap(), Target::Fly);
}

#[test]
fn parse_target_docker_compose() {
    assert_eq!(
        "docker-compose".parse::<Target>().unwrap(),
        Target::DockerCompose
    );
}

#[test]
fn parse_target_azure_container_apps() {
    assert_eq!(
        "azure-container-apps".parse::<Target>().unwrap(),
        Target::AzureContainerApps
    );
}

#[test]
fn parse_target_aws_app_runner() {
    assert_eq!(
        "aws-app-runner".parse::<Target>().unwrap(),
        Target::AwsAppRunner
    );
}

#[test]
fn parse_target_aws_ecs() {
    assert_eq!("aws-ecs".parse::<Target>().unwrap(), Target::AwsEcs);
}

#[test]
fn parse_target_gcp_cloud_run() {
    assert_eq!(
        "gcp-cloud-run".parse::<Target>().unwrap(),
        Target::GcpCloudRun
    );
}

#[test]
fn parse_target_unknown_is_error() {
    assert!("nomad".parse::<Target>().is_err());
}

#[test]
fn parse_target_unknown_error_mentions_all_targets() {
    let err = "nomad".parse::<Target>().unwrap_err();
    for name in [
        "fly",
        "docker-compose",
        "azure-container-apps",
        "aws-app-runner",
        "aws-ecs",
        "gcp-cloud-run",
        "kubernetes",
    ] {
        assert!(err.contains(name), "error must mention '{name}': {err}");
    }
}
