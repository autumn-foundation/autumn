//! The AWS deploy workflow.

use super::*;

// ── aws-deploy.yml workflow ───────────────────────────────────────────────

#[test]
fn aws_workflow_triggers_on_tag_push_and_manual_dispatch() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(
        content.contains("tags:") && content.contains("\"v*\""),
        "{content}"
    );
    assert!(content.contains("workflow_dispatch"), "{content}");
}

#[test]
fn aws_workflow_never_hardcodes_credentials() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(
        content.contains("secrets.AWS_ROLE_ARN"),
        "the workflow must source the deploy role from a repository secret: {content}"
    );
    assert!(
        content.contains("id-token: write"),
        "the workflow must request OIDC token permission for AWS login: {content}"
    );
    assert!(
        !content.to_lowercase().contains("aws_secret_access_key"),
        "the workflow must not use long-lived AWS access keys: {content}"
    );
}

#[test]
fn aws_workflow_never_uses_the_invalid_output_none_value() {
    // "none" is not a valid AWS CLI --output value: the command exits
    // non-zero. Older CLIs lack "off" too, so output goes to a redirect.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(
        !content.contains("--output none"),
        "the workflow must not pass the invalid --output none value to the AWS CLI: {content}"
    );
}

#[test]
fn aws_workflow_runs_migrations_before_updating_the_service() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let migrate_pos = content
        .find("Run database migrations")
        .expect("workflow must run migrations");
    let deploy_pos = content
        .find("Deploy new image to the ECS service")
        .expect("workflow must deploy to ECS");
    assert!(
        migrate_pos < deploy_pos,
        "migrations must run BEFORE the ECS service is updated: {content}"
    );
}

#[test]
fn aws_workflow_aborts_deploy_on_migration_failure() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let migrate_step = content
        .split("Run database migrations")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("must find the migration step");
    assert!(
        migrate_step.contains("exit 1"),
        "the migration step must exit non-zero on failure so the job (and therefore \
             the deploy step after it) aborts: {migrate_step}"
    );
}

#[test]
fn aws_workflow_serializes_overlapping_runs() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(content.contains("concurrency:"), "{content}");
    assert!(content.contains("cancel-in-progress: false"), "{content}");
}

#[test]
fn aws_workflow_guards_against_superseded_run_before_migrating() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let guard_pos = content
        .find("Abort if a newer run of this workflow exists")
        .expect("workflow must guard against superseded runs");
    let migrate_pos = content.find("Run database migrations").unwrap();
    assert!(
        guard_pos < migrate_pos,
        "the staleness guard must run BEFORE migrating: {content}"
    );
}

#[test]
fn aws_workflow_image_tag_is_unique_per_execution() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(content.contains("GITHUB_RUN_ID"), "{content}");
    assert!(content.contains("GITHUB_RUN_ATTEMPT"), "{content}");
}

#[test]
fn aws_workflow_sanitizes_ref_name_for_docker_tag() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(
        content.contains("tr -c 'A-Za-z0-9_.-' '-'"),
        "the workflow must map every character outside Docker's tag charset to '-': {content}"
    );
}

#[test]
fn aws_workflow_image_tag_never_starts_with_invalid_character() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(
        content.contains("sed -E 's/^[.-]+//'"),
        "the workflow must strip a leading '.'/'-' left over from ref sanitization — \
             Docker's tag grammar requires the first character to be a word character: {content}"
    );
}

#[test]
fn aws_workflow_grants_actions_read_for_the_staleness_guard() {
    // A `permissions:` block limits GITHUB_TOKEN to the listed scopes. The
    // staleness guard's `gh api` call needs `actions: read`, or it 403s on
    // every run.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let permissions_block = content
        .split("permissions:")
        .nth(1)
        .and_then(|rest| rest.split("\n\n").next())
        .expect("workflow must declare a permissions block");
    assert!(
        permissions_block.contains("actions: read"),
        "the permissions block must grant actions: read for the staleness-guard \
             step's `gh api .../actions/workflows/.../runs` call: {permissions_block}"
    );
}

#[test]
fn aws_workflow_documents_describe_task_definition_permission() {
    // The registration steps call `describe-task-definition`, a separate IAM
    // action. Without it in the CI role policy the first deploy 403s.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let header = content
        .split("\nname: aws-deploy")
        .next()
        .expect("workflow must have a header comment before `name:`");
    assert!(
        header.contains("DescribeTaskDefinition"),
        "the header's documented IAM policy must include ecs:DescribeTaskDefinition: {header}"
    );
    assert!(
        !header.contains("granted ecr:*"),
        "the header must not recommend granting account-wide ecr:* — scope ECR access \
             to the repository ARN instead: {header}"
    );
}

#[test]
fn aws_workflow_subnet_ids_env_is_used_as_json_directly_not_reparsed_from_csv() {
    // ECS_PRIVATE_SUBNET_IDS is already the JSON array that
    // `terraform output -json private_subnet_ids | jq -c .` prints. A
    // comma-split rebuild would mangle it.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(
        content.contains("SUBNETS=$(echo \"$ECS_PRIVATE_SUBNET_IDS\" | jq -c .)"),
        "the migration step must treat ECS_PRIVATE_SUBNET_IDS as JSON already, not \
             reconstruct it from a comma-separated split: {content}"
    );
    assert!(
        !content.contains("tr ',' '\\n' | jq -R ."),
        "the migration step must not reconstruct a JSON array via comma-split: {content}"
    );
}

#[test]
fn aws_workflow_passes_git_provenance_build_args_to_docker() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    for arg in [
        "AUTUMN_BUILD_GIT_SHA",
        "AUTUMN_BUILD_GIT_SHA_SHORT",
        "AUTUMN_BUILD_GIT_BRANCH",
        "AUTUMN_BUILD_GIT_DIRTY",
        "AUTUMN_BUILD_TIMESTAMP",
    ] {
        assert!(content.contains(arg), "{content}");
    }
}

#[test]
fn aws_workflow_registers_new_task_definitions_before_running_or_deploying() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let register_app_pos = content
        .find("register_app")
        .expect("must register the app task def");
    let register_migrate_pos = content
        .find("register_migrate")
        .expect("must register the migrate task def");
    let migrate_pos = content.find("Run database migrations").unwrap();
    let deploy_pos = content.find("Deploy new image to the ECS service").unwrap();
    assert!(register_migrate_pos < migrate_pos, "{content}");
    assert!(register_app_pos < deploy_pos, "{content}");
}

#[test]
fn aws_workflow_strips_bootstrap_entrypoint_only_from_the_app_registration() {
    // The bootstrap "app" task overrides entryPoint and command for nginx. Carried
    // onto the real image, which has no nginx, the container would exit at once.
    // The migrate task's `autumn migrate` command is permanent and stays.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let app_step = content
        .split("Register a new \"app\" task definition revision")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("must find the app registration step");
    assert!(
        app_step
            .contains("del(.containerDefinitions[0].entryPoint, .containerDefinitions[0].command)"),
        "the app registration step must strip the bootstrap entryPoint/command before \
             registering the real image: {app_step}"
    );
    let migrate_step = content
        .split("Register a new \"migrate\" task definition revision")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("must find the migrate registration step");
    assert!(
        !migrate_step.contains("del(.containerDefinitions[0].entryPoint"),
        "the migrate registration step must NOT strip its own (intentional, permanent) \
             command: {migrate_step}"
    );
}

#[test]
fn aws_workflow_waits_for_service_stability_after_deploying() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(
        content.contains("aws ecs wait services-stable"),
        "the workflow must wait for the new deployment to stabilize (so the circuit \
             breaker's rollback has a chance to be observed) rather than exiting immediately \
             after force-new-deployment: {content}"
    );
}

#[test]
fn aws_workflow_detects_circuit_breaker_rollback_after_stabilizing() {
    // `services-stable` passes when any one deployment is at its desired
    // count. After a circuit-breaker rollback the previous revision
    // satisfies it, so the step checks the PRIMARY task definition.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let deploy_step = content
        .split("Deploy new image to the ECS service")
        .nth(1)
        .and_then(|rest| rest.split("env:").next())
        .expect("must find the deploy step");
    assert!(
        deploy_step.contains("deployments[?status=='PRIMARY']")
            || deploy_step.contains("deployments[?status==`PRIMARY`]"),
        "the deploy step must inspect the PRIMARY deployment's task definition after \
             waiting: {deploy_step}"
    );
    assert!(
        deploy_step.contains("DEPLOYED_TASK_DEF") && deploy_step.contains("APP_TASK_DEF_ARN"),
        "the deploy step must compare the deployed task definition against the requested \
             one and fail if they differ: {deploy_step}"
    );
}

#[test]
fn aws_workflow_stops_migration_task_on_timeout() {
    // ECS tasks have no runtime limit. A timed-out migration left running
    // would overlap the next deploy's migration once the concurrency
    // group is released.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let migrate_step = content
        .split("Run database migrations")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("must find the migration step");
    let timeout_block = migrate_step
        .split("did not finish within the time budget")
        .nth(1)
        .expect("must find the timeout-budget-exceeded branch");
    assert!(
        timeout_block.contains("aws ecs stop-task"),
        "the timeout branch must explicitly stop the migration task, not just exit: \
             {timeout_block}"
    );
    assert!(
        timeout_block.contains("wait tasks-stopped"),
        "the timeout branch must wait for the stop to actually take effect before this \
             job (and its concurrency group) releases: {timeout_block}"
    );
}

#[test]
fn aws_workflow_documents_stop_task_permission() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    let header = content
        .split("\nname: aws-deploy")
        .next()
        .expect("workflow must have a header comment before `name:`");
    assert!(
        header.contains("StopTask"),
        "the header's documented IAM policy must include ecs:StopTask, used to kill a \
             timed-out migration task: {header}"
    );
}

// ── aws-ecs workflow discoverability (git root vs. workspace member) ──────

#[test]
fn aws_ecs_workflow_relocation_warning_flags_a_nested_workspace_member() {
    let tmp = TempDir::new().unwrap();
    let git_root = tmp.path().to_path_buf();
    fs::create_dir_all(git_root.join(".git")).unwrap();
    let member_dir = git_root.join("examples").join("blog");
    fs::create_dir_all(&member_dir).unwrap();

    let warning =
        nested_workflow_relocation_warning(&member_dir, ".github/workflows/aws-deploy.yml")
            .expect("a workflow nested under a workspace member must be flagged");
    assert!(warning.contains("aws-deploy.yml"), "{warning}");
    assert!(
        warning.contains("working-directory: examples/blog"),
        "{warning}"
    );
}

#[test]
fn is_terraform_target_covers_all_terraform_targets() {
    assert!(is_terraform_target(Target::AzureContainerApps));
    assert!(is_terraform_target(Target::AwsAppRunner));
    assert!(is_terraform_target(Target::AwsEcs));
    assert!(is_terraform_target(Target::GcpCloudRun));
    assert!(!is_terraform_target(Target::Default));
    assert!(!is_terraform_target(Target::Fly));
    assert!(!is_terraform_target(Target::DockerCompose));
}
