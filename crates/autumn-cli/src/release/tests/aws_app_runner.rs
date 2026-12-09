//! The `aws-app-runner` target.

use super::*;

// ── --target=aws-app-runner ─────────────────────────────────────────────────

#[test]
fn aws_app_runner_target_creates_all_expected_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    for name in [
        "main.tf",
        "variables.tf",
        "outputs.tf",
        "terraform.tfvars.example",
    ] {
        assert!(
            dir.join(name).is_file(),
            "{name} must be created for --target=aws-app-runner"
        );
    }
    assert!(dir.join("Dockerfile").is_file());
    assert!(dir.join(".dockerignore").is_file());
    assert!(dir.join("autumn.production.toml.example").is_file());
}

#[test]
fn aws_app_runner_target_does_not_create_a_workflow() {
    // aws-app-runner is the minimal path: no CI workflow, unlike
    // azure-container-apps and aws-ecs.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    let files = init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    assert!(
        !files.iter().any(|f| f.contains(".github/workflows")),
        "aws-app-runner must not emit a CI workflow: {files:?}"
    );
    assert!(!dir.join(".github").exists());
}

#[test]
fn default_target_does_not_create_aws_app_runner_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    for name in [
        "main.tf",
        "variables.tf",
        "outputs.tf",
        "terraform.tfvars.example",
    ] {
        assert!(
            !dir.join(name).exists(),
            "{name} must NOT be created for the default target"
        );
    }
}

#[test]
fn aws_app_runner_main_tf_has_ecr_and_app_runner_service() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("aws_ecr_repository"),
        "main.tf must provision an ECR repository: {content}"
    );
    assert!(
        content.contains("resource \"aws_apprunner_service\""),
        "main.tf must provision the App Runner service: {content}"
    );
}

#[test]
fn aws_app_runner_main_tf_has_vpc_and_vpc_connector() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("resource \"aws_vpc\""),
        "main.tf must provision a VPC: {content}"
    );
    assert!(
        content.contains("aws_apprunner_vpc_connector"),
        "main.tf must provision an App Runner VPC connector so App Runner can reach RDS \
             privately: {content}"
    );
}

#[test]
fn aws_app_runner_main_tf_has_nat_gateway_for_general_egress() {
    // egress_type = "VPC" routes all outbound traffic through the private
    // subnets, so without a NAT gateway every non-RDS call hangs or fails.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("aws_nat_gateway"),
        "main.tf must provision a NAT gateway so the app's own outbound traffic \
             (not just RDS-bound traffic) keeps working once egress_type = \"VPC\": {content}"
    );
    assert!(
        content.contains("egress_type       = \"VPC\"")
            || content.contains("egress_type = \"VPC\""),
        "main.tf must route App Runner egress through the VPC connector: {content}"
    );
}

#[test]
fn aws_app_runner_main_tf_has_rds_postgres() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("resource \"aws_db_instance\""),
        "main.tf must provision an RDS Postgres instance: {content}"
    );
    assert!(
        content.contains("engine         = \"postgres\"")
            || content.contains("engine = \"postgres\""),
        "the RDS instance must use the postgres engine: {content}"
    );
    assert!(
        content.contains("publicly_accessible    = false")
            || content.contains("publicly_accessible = false"),
        "RDS must not be publicly accessible: {content}"
    );
}

#[test]
fn aws_app_runner_provisions_a_reachable_one_shot_migration_task() {
    // App Runner has no release-phase hook and RDS is private, so main.tf
    // provisions compute inside the VPC for `autumn migrate`.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    for resource in [
        "resource \"aws_ecs_cluster\" \"migrate\"",
        "resource \"aws_ecs_task_definition\" \"migrate\"",
        "resource \"aws_iam_role\" \"migrate_execution\"",
        "resource \"aws_iam_role\" \"migrate_task\"",
    ] {
        assert!(
            content.contains(resource),
            "main.tf must declare {resource} so the migration task has somewhere \
                 to run: {content}"
        );
    }
    let task_def_block = content
        .split("resource \"aws_ecs_task_definition\" \"migrate\"")
        .nth(1)
        .expect("main.tf must declare the migrate task definition");
    assert!(
        task_def_block.contains("autumn migrate"),
        "the migrate task must actually run `autumn migrate`: {task_def_block}"
    );
    assert!(
        task_def_block.contains("aws_secretsmanager_secret.database_url.arn"),
        "the migrate task must be able to read the derived database URL: {task_def_block}"
    );
}

#[test]
fn aws_app_runner_migration_task_reuses_the_vpc_connector_security_group() {
    // RDS's ingress rule only trusts aws_security_group.vpc_connector, so
    // the migration task runs with that group, exported as an output.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let outputs = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    for name in [
        "migrate_cluster_name",
        "migrate_task_family",
        "private_subnet_ids",
        "vpc_connector_security_group_id",
    ] {
        assert!(
            outputs.contains(&format!("output \"{name}\"")),
            "outputs.tf must declare output \"{name}\" for the migration task's \
                 `aws ecs run-task` call: {outputs}"
        );
    }
    assert!(
        outputs.contains("aws_security_group.vpc_connector.id"),
        "vpc_connector_security_group_id must reuse the SAME security group RDS's \
             ingress rule trusts, not a new one: {outputs}"
    );
}

#[test]
fn aws_app_runner_main_tf_derives_database_url_not_a_variable() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    assert!(
        main_tf.contains("AUTUMN_DATABASE__PRIMARY_URL"),
        "main.tf must wire the primary DB URL: {main_tf}"
    );
    assert!(
        main_tf.contains("aws_db_instance.this.address"),
        "the database URL must be derived from the RDS instance this apply creates, \
             not pre-computed: {main_tf}"
    );
    assert!(
        !variables_tf.contains("variable \"database_url\""),
        "there must be no database_url variable — a single apply must be able to \
             derive it end-to-end: {variables_tf}"
    );
}

#[test]
fn aws_app_runner_secrets_have_no_default_and_are_sensitive() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("variables.tf")).unwrap();
    for var in ["database_admin_password", "signing_secret"] {
        let block = content
            .split(&format!("variable \"{var}\""))
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .unwrap_or_else(|| panic!("variables.tf must declare variable \"{var}\": {content}"));
        assert!(
            block.contains("sensitive   = true") || block.contains("sensitive = true"),
            "{var} must be sensitive: {block}"
        );
        assert!(
            !block.contains("default"),
            "{var} must not have a default (never commit a real secret value): {block}"
        );
    }
}

#[test]
fn aws_app_runner_no_committed_secret_literals() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    for name in ["main.tf", "variables.tf", "terraform.tfvars.example"] {
        let content = fs::read_to_string(dir.join(name)).unwrap();
        assert!(
            !content.to_lowercase().contains("password =\""),
            "{name} must not contain a literal password assignment: {content}"
        );
    }
}

#[test]
fn aws_app_runner_service_bootstraps_from_public_placeholder_and_ignores_drift() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let service_block = content
        .split("resource \"aws_apprunner_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare the App Runner service");
    assert!(
        service_block.contains("var.bootstrap_image"),
        "the App Runner service must start from the bootstrap placeholder image: {service_block}"
    );
    assert!(
        service_block.contains(
            "ignore_changes = [source_configuration, instance_configuration[0].instance_role_arn, health_check_configuration]"
        ),
        "the App Runner service must ignore source_configuration drift once CI/the manual \
             walkthrough deploys the real image: {service_block}"
    );
}

#[test]
fn aws_app_runner_instance_sizing_vars_stay_terraform_managed_after_cutover() {
    // The cutover call only sets instance_role_arn. Ignoring all of
    // instance_configuration would stop `terraform apply` from applying
    // var.instance_cpu/instance_memory changes (#2256).
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let service_block = content
        .split("resource \"aws_apprunner_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare the App Runner service");
    let lifecycle_block = service_block
        .split("lifecycle {")
        .nth(1)
        .expect("the App Runner service must declare a lifecycle block");
    assert!(
        lifecycle_block.contains("ignore_changes = [source_configuration, instance_configuration[0].instance_role_arn, health_check_configuration]"),
        "only instance_role_arn must be ignored within instance_configuration, so \
             var.instance_cpu/var.instance_memory changes still reach AWS on \
             `terraform apply`: {lifecycle_block}"
    );
    assert!(
        !lifecycle_block.contains("instance_configuration,")
            && !lifecycle_block.contains("instance_configuration]"),
        "instance_configuration must not be ignored as a whole block — that would \
             also suppress cpu/memory resizing: {lifecycle_block}"
    );
}

#[test]
fn aws_app_runner_instance_sizing_vars_are_declared_and_wired() {
    // The narrowed `ignore_changes` only helps while instance_cpu and
    // instance_memory are declared and wired in (#2256).
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();

    let variables = fs::read_to_string(dir.join("variables.tf")).unwrap();
    assert!(
        variables.contains("variable \"instance_cpu\""),
        "variables.tf must declare instance_cpu: {variables}"
    );
    assert!(
        variables.contains("variable \"instance_memory\""),
        "variables.tf must declare instance_memory: {variables}"
    );

    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    let instance_block = main_tf
        .split("instance_configuration {")
        .nth(1)
        .and_then(|block| block.split('}').next())
        .expect("service must declare instance_configuration");
    assert!(
        instance_block.contains("cpu                = var.instance_cpu"),
        "instance_configuration must wire cpu from var.instance_cpu: {instance_block}"
    );
    assert!(
        instance_block.contains("memory             = var.instance_memory"),
        "instance_configuration must wire memory from var.instance_memory: {instance_block}"
    );
}

#[test]
fn aws_app_runner_bootstrap_health_check_matches_the_placeholder_not_the_real_app() {
    // `terraform apply` waits for the service to be stable, so a check on
    // port 3000 / "/ready" would hang against the nginx placeholder, which
    // serves "/" on 80. The cutover call sets the real port and path.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("port = \"80\""),
        "the bootstrap image_configuration must declare port 80 (nginx's real default), \
             not 3000: {content}"
    );
    let health_check_block = content
        .split("health_check_configuration {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("main.tf must declare health_check_configuration");
    assert!(
        health_check_block.contains("path     = \"/\""),
        "the bootstrap health check must probe \"/\" (nginx's default 200 response), \
             not \"/ready\": {health_check_block}"
    );
}

#[test]
fn aws_app_runner_ignores_health_check_drift_after_cutover_restores_it() {
    // The cutover call switches the health check from "/" to "/ready". A
    // later `terraform apply` would otherwise revert it as drift.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let service_block = content
        .split("resource \"aws_apprunner_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare the App Runner service");
    assert!(
        service_block.contains(
            "ignore_changes = [source_configuration, instance_configuration[0].instance_role_arn, health_check_configuration]"
        ),
        "the App Runner service must ignore health_check_configuration drift alongside \
             source_configuration: {service_block}"
    );
}

#[test]
fn aws_app_runner_instance_role_secrets_policy_is_scoped_not_wildcard() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let policy_block = content
        .split("data \"aws_iam_policy_document\" \"apprunner_instance_secrets\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("main.tf must declare the instance role's secrets policy document");
    assert!(
        !policy_block.contains("resources = [\"*\"]") && !policy_block.contains("\"*\""),
        "the instance role's secrets access must be scoped to specific secret ARNs, \
             never a wildcard: {policy_block}"
    );
    assert!(
        policy_block.contains("aws_secretsmanager_secret.database_url.arn"),
        "the secrets policy must reference the database_url secret ARN: {policy_block}"
    );
}

#[test]
fn aws_app_runner_public_bootstrap_has_no_production_secrets_or_runtime_role() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let service = content
        .split("resource \"aws_apprunner_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare the App Runner service");
    assert!(!service.contains("runtime_environment_secrets ="));
    let instance = service
        .split("instance_configuration {")
        .nth(1)
        .and_then(|block| block.split('}').next())
        .expect("service must configure its bootstrap instance size");
    assert!(!instance.contains("instance_role_arn"));

    let outputs = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    assert!(outputs.contains("output \"apprunner_instance_role_arn\""));
}

#[test]
fn aws_app_runner_public_bootstrap_does_not_wait_for_or_access_secrets() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let service_block = content
        .split("resource \"aws_apprunner_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare aws_apprunner_service.this");
    assert!(!service_block.contains("aws_iam_role_policy.apprunner_instance_secrets"));
    assert!(!service_block.contains("aws_secretsmanager_secret_version.database_url"));
    assert!(!service_block.contains("aws_secretsmanager_secret_version.signing_secret"));
}

#[test]
fn aws_app_runner_names_are_sanitized_for_underscored_uppercase_project_name() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "My_Test_App");
    init(&dir, "My_Test_App", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("lower(replace(var.app_name"),
        "main.tf must lowercase and sanitize app_name for AWS resource names: {content}"
    );
}

#[test]
fn aws_app_runner_postgres_database_name_avoids_reserved_names() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    for reserved in ["postgres", "rdsadmin", "template0", "template1"] {
        assert!(
            content.contains(&format!("\"{reserved}\"")),
            "the reserved-name guard must list {reserved:?}: {content}"
        );
    }
}

#[test]
fn aws_app_runner_target_adds_terraform_gitignore_entries() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".gitignore")).unwrap();
    for line in TERRAFORM_GITIGNORE_ENTRIES {
        assert!(content.lines().any(|l| l.trim() == *line), "{content}");
    }
}

#[test]
fn aws_app_runner_dockerignore_excludes_terraform_state() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".dockerignore")).unwrap();
    for pattern in [".terraform/", "*.tfstate", "terraform.tfvars"] {
        assert!(content.contains(pattern), "{content}");
    }
}

#[test]
fn aws_app_runner_outputs_tf_declares_expected_outputs_with_no_unsubstituted_placeholders() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    for name in [
        "region",
        "app_url",
        "service_arn",
        "service_name",
        "ecr_repository_url",
        "apprunner_access_role_arn",
        "database_url_secret_arn",
        "signing_secret_secret_arn",
    ] {
        assert!(
            content.contains(&format!("output \"{name}\"")),
            "outputs.tf must declare output \"{name}\": {content}"
        );
    }
    assert!(
        !content.contains("{{"),
        "outputs.tf must not contain any unsubstituted template placeholders: {content}"
    );
}

#[test]
fn aws_app_runner_region_output_reflects_the_configured_region_variable() {
    // The deploy walkthrough sets AWS_REGION from this output, so every
    // `aws` call targets the region Terraform used.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    assert!(content.contains("value       = var.region"), "{content}");
}

#[test]
fn aws_app_runner_secret_arn_outputs_reference_the_real_secrets() {
    // The cutover `update-service` call replaces the image configuration,
    // so it re-supplies RuntimeEnvironmentSecrets from these ARNs.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    assert!(
        content.contains("aws_secretsmanager_secret.database_url.arn"),
        "{content}"
    );
    assert!(
        content.contains("aws_secretsmanager_secret.signing_secret.arn"),
        "{content}"
    );
}

#[test]
fn aws_app_runner_gitignore_merge_is_idempotent_on_repeat_init() {
    // The merge is tested on azure-container-apps; this pins that
    // aws-app-runner uses it under --force too.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join(".gitignore"), "/target\n.env\n").unwrap();

    init(&dir, "my-app", false, Target::AwsAppRunner, InWeb).unwrap();
    init(&dir, "my-app", true, Target::AwsAppRunner, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert!(
        content.contains("/target") && content.contains(".env"),
        "{content}"
    );
    for line in TERRAFORM_GITIGNORE_ENTRIES {
        let count = content.lines().filter(|l| l.trim() == *line).count();
        assert_eq!(count, 1, "`{line}` must appear exactly once: {content}");
    }
}
