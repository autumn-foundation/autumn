//! The `aws-ecs` target.

use super::*;

// ── --target=aws-ecs ─────────────────────────────────────────────────────────

#[test]
fn aws_ecs_target_creates_all_expected_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    for name in [
        "main.tf",
        "variables.tf",
        "outputs.tf",
        "terraform.tfvars.example",
        ".github/workflows/aws-deploy.yml",
    ] {
        assert!(
            dir.join(name).is_file(),
            "{name} must be created for --target=aws-ecs"
        );
    }
    assert!(dir.join("Dockerfile").is_file());
    assert!(dir.join(".dockerignore").is_file());
    assert!(dir.join("autumn.production.toml.example").is_file());
}

#[test]
fn aws_ecs_target_returns_nested_workflow_path_in_created_list() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    let files = init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    assert!(
        files
            .iter()
            .any(|f| f == ".github/workflows/aws-deploy.yml"),
        "created-files list must include the nested workflow path: {files:?}"
    );
}

#[test]
fn default_target_does_not_create_aws_ecs_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    for name in [
        "main.tf",
        "variables.tf",
        "outputs.tf",
        "terraform.tfvars.example",
        ".github/workflows/aws-deploy.yml",
    ] {
        assert!(
            !dir.join(name).exists(),
            "{name} must NOT be created for the default target"
        );
    }
}

#[test]
fn aws_ecs_main_tf_has_vpc_with_public_and_private_subnets_across_two_azs() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(content.contains("resource \"aws_vpc\""), "{content}");
    assert!(
        content.contains("resource \"aws_subnet\" \"public\"")
            && content.contains("count                   = 2"),
        "main.tf must provision 2 public subnets: {content}"
    );
    assert!(
        content.contains("resource \"aws_subnet\" \"private\"")
            && content.contains("count             = 2"),
        "main.tf must provision 2 private subnets: {content}"
    );
    assert!(
        content.contains("data \"aws_availability_zones\""),
        "subnets must be spread across AZs discovered at apply time, not hardcoded: {content}"
    );
}

#[test]
fn aws_ecs_main_tf_has_alb_with_https_redirect_and_dns_validated_cert() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("resource \"aws_lb\" \"this\""),
        "main.tf must provision an ALB: {content}"
    );
    assert!(
        content.contains("resource \"aws_acm_certificate\""),
        "main.tf must provision an ACM certificate: {content}"
    );
    assert!(
        content.contains("validation_method = \"DNS\""),
        "the ACM certificate must use DNS validation: {content}"
    );
    assert!(
        content.contains("aws_acm_certificate_validation"),
        "main.tf must wait for certificate validation before wiring the HTTPS listener: {content}"
    );
    let http_listener = content
        .split("resource \"aws_lb_listener\" \"http\"")
        .nth(1)
        .and_then(|rest| rest.split("\nresource").next())
        .expect("main.tf must declare the HTTP listener");
    assert!(
        http_listener.contains("HTTP_301") && http_listener.contains("HTTPS"),
        "the HTTP listener must redirect to HTTPS: {http_listener}"
    );
}

#[test]
fn aws_ecs_alb_and_target_group_names_never_exceed_32_char_limit() {
    // AWS caps ALB and target group names at 32 characters. The capped
    // base plus the longest suffix must fit.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let base_cap_line = content
        .lines()
        .find(|l| l.trim_start().starts_with("app_name_safe = trim(substr("))
        .expect("main.tf must declare app_name_safe via a bounded substr()");
    assert!(
        base_cap_line.contains(", 20)"),
        "expected a 20-char base cap: {base_cap_line}"
    );
    // 20 (base) + "-migrate-tg" (11) = 31 <= 32.
    assert!(20 + "-migrate-tg".len() <= 32);
    assert!(
        content.contains("\"${local.app_name_safe}-alb\""),
        "the ALB must be named from the sanitized/capped local: {content}"
    );
    assert!(
        content.contains("\"${local.app_name_safe}-tg\""),
        "the target group must be named from the sanitized/capped local: {content}"
    );
}

#[test]
fn aws_ecs_main_tf_has_ecs_fargate_cluster_task_and_service_with_circuit_breaker() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("resource \"aws_ecs_cluster\""),
        "{content}"
    );
    assert!(
        content.contains("resource \"aws_ecs_task_definition\" \"app\"")
            && content.contains("FARGATE"),
        "{content}"
    );
    assert!(
        content.contains("resource \"aws_ecs_service\" \"this\""),
        "{content}"
    );
    let service_block = content
        .split("resource \"aws_ecs_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare the ECS service");
    assert!(
        service_block.contains("deployment_circuit_breaker")
            && service_block.contains("rollback = true"),
        "the ECS service must enable circuit-breaker rollback: {service_block}"
    );
}

#[test]
fn aws_ecs_service_waits_for_secret_versions_before_starting() {
    // local.container_secrets references only the secret ARNs, not the
    // *_version resources that write the values. Without depends_on, tasks
    // can start before the values exist and the circuit breaker fails the
    // first deployment.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let service_block = content
        .split("resource \"aws_ecs_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare the ECS service");
    for dep in [
        "aws_secretsmanager_secret_version.database_url",
        "aws_secretsmanager_secret_version.signing_secret",
        "aws_secretsmanager_secret_version.redis_url",
    ] {
        assert!(
            service_block.contains(dep),
            "aws_ecs_service.this must depend on {dep}, not just the secret \
                 container it references by ARN: {service_block}"
        );
    }
}

#[test]
fn aws_ecs_service_waits_for_execution_role_policies_before_starting() {
    // execution_role_arn orders creation after the role, not its policies.
    // Without depends_on, tasks can start before the role may pull the
    // image, ship logs or inject secrets.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let service_block = content
        .split("resource \"aws_ecs_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare the ECS service");
    for dep in [
        "aws_iam_role_policy_attachment.execution_managed",
        "aws_iam_role_policy.execution_secrets",
    ] {
        assert!(
            service_block.contains(dep),
            "aws_ecs_service.this must depend on {dep}, not just the execution \
                 role itself: {service_block}"
        );
    }
}

#[test]
fn aws_ecs_task_definitions_bootstrap_from_placeholder_and_ignore_drift() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    for family in ["app", "migrate"] {
        let block = content
            .split(&format!(
                "resource \"aws_ecs_task_definition\" \"{family}\""
            ))
            .nth(1)
            .and_then(|rest| rest.split("\nresource").next())
            .unwrap_or_else(|| panic!("main.tf must declare the {family} task definition"));
        assert!(
            block.contains("var.bootstrap_image"),
            "{family} task must use the bootstrap image: {block}"
        );
        assert!(
            block.contains("ignore_changes = [container_definitions]"),
            "{family} task definition must ignore container_definitions drift once CI \
                 registers real revisions: {block}"
        );
    }
    let service_block = content
        .split("resource \"aws_ecs_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare the ECS service");
    assert!(
        service_block.contains("ignore_changes = [task_definition, desired_count]"),
        "the ECS service must ignore task_definition drift so CI-registered revisions \
             aren't reverted by a later `terraform apply`: {service_block}"
    );
}

#[test]
fn aws_ecs_public_app_bootstrap_has_no_secrets_and_deploy_restores_them() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, Split).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let app = content
        .split("resource \"aws_ecs_task_definition\" \"app\"")
        .nth(1)
        .and_then(|block| block.split("\nresource").next())
        .expect("main.tf must declare the app task definition");
    assert!(app.contains("secrets     = []"));

    let workflow = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert!(workflow.contains("--argjson SECRETS"));
    assert!(workflow.contains(".containerDefinitions[0].secrets = $SECRETS"));
}

#[test]
fn aws_ecs_migrate_task_carries_the_full_app_secret_set() {
    // CI and the manual walkthrough copy the migrate task's `secrets` onto
    // the app task when registering the real image, so the migrate task
    // carries the app's full secret set, not only the database URL (#2255).
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let migrate = content
        .split("resource \"aws_ecs_task_definition\" \"migrate\"")
        .nth(1)
        .and_then(|block| block.split("\nresource").next())
        .expect("main.tf must declare the migrate task definition");
    assert!(
        migrate.contains("secrets = local.container_secrets"),
        "the migrate task must reuse the full app secret list, not a \
             narrower hand-picked one: {migrate}"
    );
    assert!(
        !migrate.contains("AUTUMN_DATABASE__PRIMARY_URL\", valueFrom"),
        "the migrate task must not hardcode a partial secret list \
             inline: {migrate}"
    );

    // Reuse only helps while the local itself carries all three secrets.
    let container_secrets_local = content
        .split("container_secrets = concat(")
        .nth(1)
        .and_then(|block| block.split("secrets_manager_arns").next())
        .expect("main.tf must declare local.container_secrets");
    for secret in [
        "AUTUMN_DATABASE__PRIMARY_URL",
        "AUTUMN_SECURITY__SIGNING_SECRET",
    ] {
        assert!(
            container_secrets_local.contains(secret),
            "local.container_secrets must include {secret}: \
                 {container_secrets_local}"
        );
    }
    assert!(
        container_secrets_local.contains("var.enable_redis_cache")
            && container_secrets_local.contains("AUTUMN_CACHE__REDIS__URL"),
        "local.container_secrets must include AUTUMN_CACHE__REDIS__URL, \
             gated by enable_redis_cache: {container_secrets_local}"
    );
}

#[test]
fn aws_ecs_ignores_desired_count_drift_managed_by_autoscaling() {
    // Application Auto Scaling changes desired_count at runtime. A later
    // `terraform apply` would otherwise reset it to var.desired_count.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let service_block = content
        .split("resource \"aws_ecs_service\" \"this\"")
        .nth(1)
        .expect("main.tf must declare the ECS service");
    assert!(
        service_block.contains("desired_count]"),
        "the ECS service must ignore desired_count drift once Application Auto Scaling \
             owns it: {service_block}"
    );
}

#[test]
fn aws_ecs_app_bootstrap_container_actually_listens_on_the_alb_health_check_port() {
    // Unlike App Runner, the target group's health check (port 3000,
    // /ready) never changes after cutover, so the bootstrap container
    // overrides nginx's entrypoint to serve it.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let app_block = content
        .split("resource \"aws_ecs_task_definition\" \"app\"")
        .nth(1)
        .and_then(|rest| rest.split("\nresource").next())
        .expect("main.tf must declare the app task definition");
    assert!(
        app_block.contains("entryPoint"),
        "the app container must override entryPoint so it runs regardless of the \
             placeholder image's own default command: {app_block}"
    );
    assert!(
        app_block.contains("listen 3000"),
        "the app container's bootstrap command must configure the placeholder to listen \
             on port 3000, matching the ALB target group: {app_block}"
    );
    assert!(
        app_block.contains("location /ready"),
        "the app container's bootstrap command must serve the same /ready path the \
             target group checks: {app_block}"
    );
    // The migrate task never runs the bootstrap image (CI registers a real
    // revision first), so it keeps its `autumn migrate` command.
    let migrate_block = content
        .split("resource \"aws_ecs_task_definition\" \"migrate\"")
        .nth(1)
        .and_then(|rest| rest.split("\nresource").next())
        .expect("main.tf must declare the migrate task definition");
    assert!(migrate_block.contains("autumn migrate"), "{migrate_block}");
}

#[test]
fn aws_ecs_main_tf_derives_database_url_not_a_variable() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    assert!(
        main_tf.contains("AUTUMN_DATABASE__PRIMARY_URL"),
        "{main_tf}"
    );
    assert!(
        main_tf.contains("aws_db_instance.this.address"),
        "{main_tf}"
    );
    assert!(
        !variables_tf.contains("variable \"database_url\""),
        "there must be no database_url variable: {variables_tf}"
    );
}

#[test]
fn aws_ecs_trusted_hosts_uses_the_required_domain_name_variable() {
    // Unlike App Runner's generated subdomain, domain_name is known before
    // the apply, so trusted hosts are right on the first apply.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS")
            && content.contains("var.domain_name"),
        "{content}"
    );
}

#[test]
fn aws_ecs_execution_role_secrets_policy_is_scoped_not_wildcard() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let policy_block = content
        .split("data \"aws_iam_policy_document\" \"execution_secrets\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("main.tf must declare the execution role's secrets policy document");
    assert!(
        !policy_block.contains("\"*\""),
        "the execution role's secrets access must be scoped, never a wildcard: {policy_block}"
    );
    assert!(
        policy_block.contains("local.secrets_manager_arns"),
        "{policy_block}"
    );
}

#[test]
fn aws_ecs_task_role_and_execution_role_are_distinct() {
    // Least privilege: the execution role (ECS agent — image pull, logs,
    // secrets injection) must be a different principal from the task
    // role (the running app container's own AWS permissions).
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("resource \"aws_iam_role\" \"execution\""),
        "{content}"
    );
    assert!(
        content.contains("resource \"aws_iam_role\" \"task\""),
        "{content}"
    );
}

#[test]
fn aws_ecs_redis_is_off_by_default_and_gated() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    let redis_var_block = variables_tf
        .split("variable \"enable_redis_cache\"")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("variables.tf must declare variable \"enable_redis_cache\"");
    assert!(
        redis_var_block.contains("default     = false"),
        "enable_redis_cache must default to false: {redis_var_block}"
    );
    assert!(
        main_tf.contains("count                       = var.enable_redis_cache ? 1 : 0")
            || main_tf.contains("count = var.enable_redis_cache ? 1 : 0"),
        "ElastiCache resources must be gated behind enable_redis_cache: {main_tf}"
    );
    assert!(
        main_tf.contains("autumn-cache-redis"),
        "main.tf must document that Redis wiring alone isn't enough — the app must \
             also depend on autumn-cache-redis: {main_tf}"
    );
}

#[test]
fn aws_ecs_scale_defaults_match_the_issue() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("variables.tf")).unwrap();
    let defaults = [
        ("desired_count", "2"),
        ("min_count", "1"),
        ("max_count", "10"),
    ];
    for (var, expected) in defaults {
        let block = content
            .split(&format!("variable \"{var}\""))
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .unwrap_or_else(|| panic!("variables.tf must declare variable \"{var}\": {content}"));
        assert!(
            block.contains(&format!("default     = {expected}")),
            "{var} must default to {expected}: {block}"
        );
    }
}

#[test]
fn aws_ecs_secrets_have_no_default_and_are_sensitive() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("variables.tf")).unwrap();
    for var in ["database_admin_password", "signing_secret"] {
        let block = content
            .split(&format!("variable \"{var}\""))
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .unwrap_or_else(|| panic!("variables.tf must declare variable \"{var}\": {content}"));
        assert!(
            block.contains("sensitive   = true") || block.contains("sensitive = true"),
            "{block}"
        );
        assert!(
            !block.contains("default"),
            "{var} must not have a default: {block}"
        );
    }
}

#[test]
fn aws_ecs_no_committed_secret_literals() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    for name in ["main.tf", "variables.tf", "terraform.tfvars.example"] {
        let content = fs::read_to_string(dir.join(name)).unwrap();
        assert!(
            !content.to_lowercase().contains("password =\""),
            "{name} must not contain a literal password assignment: {content}"
        );
    }
}

#[test]
fn aws_ecs_target_adds_terraform_gitignore_entries() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".gitignore")).unwrap();
    for line in TERRAFORM_GITIGNORE_ENTRIES {
        assert!(content.lines().any(|l| l.trim() == *line), "{content}");
    }
}

#[test]
fn aws_ecs_dockerignore_excludes_terraform_state() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".dockerignore")).unwrap();
    for pattern in [".terraform/", "*.tfstate", "terraform.tfvars"] {
        assert!(content.contains(pattern), "{content}");
    }
}

#[test]
fn aws_ecs_outputs_tf_declares_expected_outputs_with_no_unsubstituted_placeholders() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    for name in [
        "region",
        "app_url",
        "alb_dns_name",
        "ecr_repository_url",
        "ecs_cluster_name",
        "ecs_service_name",
        "app_task_family",
        "migrate_task_family",
        "private_subnet_ids",
        "ecs_tasks_security_group_id",
        "execution_role_arn",
        "task_role_arn",
    ] {
        assert!(
            content.contains(&format!("output \"{name}\"")),
            "outputs.tf must declare output \"{name}\" — aws-deploy.yml's header \
                 comment tells operators to source CI config/IAM grants from it: {content}"
        );
    }
    assert!(
        !content.contains("{{"),
        "outputs.tf must not contain any unsubstituted template placeholders: {content}"
    );
}

#[test]
fn aws_ecs_region_output_reflects_the_configured_region_variable() {
    // The walkthrough's AWS_REGION and aws-deploy.yml's AWS_REGION repo
    // variable both come from this output.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    assert!(content.contains("value       = var.region"), "{content}");
}

#[test]
fn aws_ecs_execution_and_task_role_arns_are_both_exported_for_ci_pass_role_grants() {
    // aws-deploy.yml's header tells operators to grant iam:PassRole on both
    // role ARNs that `terraform output` prints.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    let outputs_tf = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    assert!(
        outputs_tf.contains("aws_iam_role.execution.arn"),
        "{outputs_tf}"
    );
    assert!(outputs_tf.contains("aws_iam_role.task.arn"), "{outputs_tf}");
}

#[test]
fn aws_ecs_gitignore_merge_is_idempotent_on_repeat_init() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join(".gitignore"), "/target\n.env\n").unwrap();

    init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap();
    init(&dir, "my-app", true, Target::AwsEcs, InWeb).unwrap();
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

#[test]
fn init_without_force_errors_if_aws_workflow_file_exists() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    fs::write(dir.join(".github/workflows/aws-deploy.yml"), "existing").unwrap();
    let err = init(&dir, "my-app", false, Target::AwsEcs, InWeb).unwrap_err();
    assert!(matches!(err, ReleaseError::FileExists(_)));
}

#[test]
fn init_with_force_overwrites_nested_aws_workflow_file() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    fs::write(dir.join(".github/workflows/aws-deploy.yml"), "old content").unwrap();
    init(&dir, "my-app", true, Target::AwsEcs, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/aws-deploy.yml")).unwrap();
    assert_ne!(content, "old content");
}
