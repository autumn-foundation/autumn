//! The Azure deploy workflow and the Azure Terraform files.

use super::*;

#[test]
fn azure_workflow_runs_the_cutover_script_after_migrations() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let workflow = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    let migrate_at = workflow
        .find("az containerapp job start \\")
        .expect("workflow must start the migration job");
    let cutover_at = workflow
        .find("run: bash azure-cutover.sh")
        .expect("workflow must run the cutover script");
    assert!(migrate_at < cutover_at);
    assert!(
        workflow.contains("AZURE_BOOTSTRAP_IMAGE: ${{ vars.AZURE_BOOTSTRAP_IMAGE }}"),
        "the workflow must pass a custom bootstrap image: {workflow}"
    );
    let cutover_step = &workflow[cutover_at..];
    let cutover_step = cutover_step
        .split("\n      - name:")
        .next()
        .unwrap_or(cutover_step);
    for split in [
        "az containerapp identity assign",
        "az containerapp registry set",
        "az containerapp secret set",
        "az containerapp update \\",
        "az containerapp ingress enable",
    ] {
        assert!(
            !workflow.contains(split),
            "only azure-cutover.sh may write the app: {split}"
        );
    }
    for var in [
        "AZURE_APP_NAME:",
        "AZURE_RESOURCE_GROUP:",
        "AZURE_MIGRATE_JOB_NAME:",
        "ACR_LOGIN_SERVER:",
        "IMAGE_TAG:",
    ] {
        assert!(
            cutover_step.contains(var),
            "the cutover step must pass {var}: {cutover_step}"
        );
    }
}

#[test]
fn variables_tf_marks_secret_inputs_sensitive_with_no_default() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("variables.tf")).unwrap();
    assert!(
        content.contains("variable \"database_admin_password\""),
        "variables.tf must declare a database_admin_password secret variable: {content}"
    );
    assert!(
        content.contains("variable \"signing_secret\""),
        "variables.tf must declare a signing_secret secret variable: {content}"
    );
    assert!(
        content.contains("sensitive   = true") || content.contains("sensitive = true"),
        "secret variables must be marked sensitive so Terraform redacts them in \
             plan/apply output: {content}"
    );
    assert!(
        !content.to_lowercase().contains("default     = \"postgres")
            && !content.contains("default = \"CHANGE_ME\""),
        "secret variables must not ship a literal default value: {content}"
    );
}

#[test]
fn variables_tf_does_not_declare_database_url() {
    // main.tf derives the connection string from the Postgres server it
    // creates. As an input, it would need a second, targeted apply.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("variables.tf")).unwrap();
    assert!(
        !content.contains("variable \"database_url\""),
        "variables.tf must NOT declare a database_url variable — it must be derived \
             in main.tf from the Postgres server the same apply creates: {content}"
    );
}

#[test]
fn variables_tf_declares_bootstrap_image() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("variables.tf")).unwrap();
    assert!(
        content.contains("variable \"bootstrap_image\""),
        "variables.tf must declare bootstrap_image, the placeholder image Terraform \
             uses before any real image has been pushed to ACR: {content}"
    );
}

#[test]
fn main_tf_provider_sets_subscription_id() {
    // AzureRM v4 requires subscription_id for plan/apply, even under
    // `az login` CLI auth.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    let provider_block = main_tf
        .split("provider \"azurerm\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the azurerm provider block");
    assert!(
        provider_block.contains("subscription_id = var.subscription_id"),
        "the azurerm provider block must set subscription_id: {provider_block}"
    );

    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    assert!(
        variables_tf.contains("variable \"subscription_id\""),
        "variables.tf must declare subscription_id: {variables_tf}"
    );

    let tfvars = fs::read_to_string(dir.join("terraform.tfvars.example")).unwrap();
    assert!(
        tfvars.contains("subscription_id"),
        "terraform.tfvars.example must mention subscription_id so operators don't \
             discover the AzureRM v4 requirement only after `terraform apply` fails: {tfvars}"
    );
}

#[test]
fn tfvars_example_generates_postgres_compliant_admin_password() {
    // Azure Postgres Flexible Server requires 3 of {uppercase, lowercase,
    // digit, symbol} in the admin password. Random `openssl rand` output
    // can miss them, so a fixed suffix with all 4 guarantees it.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("terraform.tfvars.example")).unwrap();
    assert!(
        content.contains("TF_VAR_database_admin_password=\"$(openssl rand -base64 18)Aa1!\""),
        "the documented database_admin_password generator must append a fixed \
             upper/lower/digit/symbol suffix so all 4 character classes are guaranteed, \
             not merely probable: {content}"
    );
}

#[test]
fn outputs_tf_has_app_fqdn_and_acr_login_server() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    assert!(
        content.contains("output \"app_fqdn\""),
        "outputs.tf must expose the app's FQDN: {content}"
    );
    assert!(
        content.contains("output \"acr_login_server\""),
        "outputs.tf must expose the ACR login server: {content}"
    );
    assert!(
        content.contains("output \"migrate_job_name\""),
        "outputs.tf must expose the migration job's name so CI can start it: {content}"
    );
    assert!(
        content.contains("output \"app_name\""),
        "outputs.tf must expose the sanitized Container App name so CI never has to \
             hardcode it: {content}"
    );
    assert!(
        !content.contains("{{"),
        "outputs.tf must not contain unsubstituted template placeholders: {content}"
    );
}

#[test]
fn outputs_tf_app_fqdn_is_the_stable_ingress_hostname_not_revision_specific() {
    // latest_revision_fqdn names one revision, not the stable ingress
    // hostname: its Host header fails the trusted-hosts check (400), and it
    // goes stale when CI creates a revision. local.app_fqdn feeds that check.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    let app_fqdn_block = content
        .split("output \"app_fqdn\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("outputs.tf must declare the app_fqdn output");
    assert!(
        app_fqdn_block.contains("local.app_fqdn"),
        "app_fqdn must be local.app_fqdn, not a revision-specific attribute: \
             {app_fqdn_block}"
    );
    assert!(
        !app_fqdn_block.contains("latest_revision_fqdn"),
        "app_fqdn must not use latest_revision_fqdn, which names a specific \
             revision rather than the stable ingress hostname: {app_fqdn_block}"
    );
}

#[test]
fn tfvars_example_documents_non_secret_defaults_without_committing_secrets() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-blog");
    init(&dir, "my-blog", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("terraform.tfvars.example")).unwrap();
    assert!(
        content.contains("my-blog"),
        "terraform.tfvars.example must substitute the project name: {content}"
    );
    assert!(
        content.contains("app_name"),
        "terraform.tfvars.example must document app_name: {content}"
    );
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        assert!(
            !trimmed.starts_with("database_url") && !trimmed.starts_with("signing_secret"),
            "terraform.tfvars.example must never assign a literal secret value: {trimmed}"
        );
    }
    assert!(
        !content.contains("{{"),
        "terraform.tfvars.example must not contain unsubstituted placeholders: {content}"
    );
}

#[test]
fn azure_workflow_triggers_on_tag_push_and_manual_dispatch() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("tags:"),
        "azure-deploy.yml must trigger on tag push: {content}"
    );
    assert!(
        content.contains("workflow_dispatch:"),
        "azure-deploy.yml must also support manual dispatch: {content}"
    );
}

#[test]
fn azure_workflow_documents_resource_group_scope_rbac() {
    // RBAC on the Container App does not reach the sibling migration job,
    // so a principal scoped to the app gets 403 starting it. The header
    // must say resource-group scope.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    // Only the header: the body's `--resource-group` flags would match too.
    let header = content
        .split("\nname: azure-deploy")
        .next()
        .expect("azure-deploy.yml must have a header comment before `name:`");
    let header_lower = header.to_lowercase();
    assert!(
        header_lower.contains("resource-group") || header_lower.contains("resource group"),
        "azure-deploy.yml's header must document resource-group-scoped Contributor \
             access, covering both the app and the migration job: {header}"
    );
    assert!(
        header_lower.contains("contributor"),
        "azure-deploy.yml's header must mention the Contributor role: {header}"
    );
}

#[test]
fn azure_workflow_builds_pushes_to_acr_and_deploys() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("docker build") || content.contains("docker/build-push-action"),
        "azure-deploy.yml must build the release image: {content}"
    );
    assert!(
        content.contains("azurecr.io"),
        "azure-deploy.yml must push to the Azure Container Registry: {content}"
    );
    assert!(
        content.contains("run: bash azure-cutover.sh"),
        "azure-deploy.yml must deploy the new image with the cutover script: {content}"
    );
}

#[test]
fn azure_workflow_passes_git_provenance_build_args_to_docker() {
    // The AUTUMN_BUILD_* ARGs default to empty and .dockerignore excludes
    // .git, so without them /actuator/info reports no git provenance.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    for arg in [
        "AUTUMN_BUILD_GIT_SHA",
        "AUTUMN_BUILD_GIT_SHA_SHORT",
        "AUTUMN_BUILD_GIT_BRANCH",
        "AUTUMN_BUILD_GIT_DIRTY",
        "AUTUMN_BUILD_TIMESTAMP",
    ] {
        assert!(
            content.contains(&format!("--build-arg {arg}=")),
            "azure-deploy.yml's docker build must pass --build-arg {arg}: {content}"
        );
    }
}

#[test]
fn azure_workflow_updates_migration_job_image_before_starting_it() {
    // `job start --image` sends an execution-template override that replaces the
    // template, dropping the `autumn migrate` command and the database URL env.
    // `job update --image` stores the image; a bare `job start` then runs it.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();

    let migration_step = content
        .split("Run database migrations")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("a 'Run database migrations' step must exist");

    let update_pos = migration_step
        .find("az containerapp job update \\")
        .expect("the migration job's image must be persisted via `job update` first");
    let start_pos = migration_step
        .find("az containerapp job start \\")
        .expect("`job start` must follow to actually run the now-updated template");
    assert!(
        update_pos < start_pos,
        "the job's image must be updated BEFORE it's started: {migration_step}"
    );

    let update_block = &migration_step[update_pos..start_pos];
    assert!(
        update_block.contains("--image"),
        "`job update` must be the one that carries --image: {update_block}"
    );

    // The `job start` invocation, up to its `EXECUTION=$(...)` closing paren.
    let start_block_end = migration_step[start_pos..]
        .find("--query name -o tsv)")
        .map(|i| start_pos + i)
        .expect("job start must capture the execution name via --query");
    let start_block = &migration_step[start_pos..start_block_end];
    assert!(
        !start_block.contains("--image"),
        "`job start` must not carry --image — that overrides (not merges) the \
             execution template, dropping the command/secret env `job update` just set: \
             {start_block}"
    );
}

#[test]
fn azure_workflow_migration_poll_budget_exceeds_job_timeout() {
    // Azure stops the migration job at replica_timeout_in_seconds. A
    // shorter poll would report a running migration as timed out and leave
    // it changing the schema after the workflow gave up.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    let job_timeout: u64 = main_tf
        .split("replica_timeout_in_seconds = ")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .and_then(|n| n.trim().parse().ok())
        .expect("main.tf must declare the migration job's replica_timeout_in_seconds");

    let workflow = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    let iterations: u64 = workflow
        .split("seq 1 ")
        .nth(1)
        .and_then(|rest| rest.split([')', ' ']).next())
        .and_then(|n| n.trim().parse().ok())
        .expect("the migration poll loop must use `seq 1 N`");
    let sleep_secs: u64 = workflow
        .split("sleep ")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .and_then(|s| s.trim().parse().ok())
        .expect("the migration poll loop must sleep a fixed number of seconds per iteration");
    let poll_budget = iterations * sleep_secs;

    assert!(
        poll_budget > job_timeout,
        "the poll budget ({poll_budget}s = {iterations} x {sleep_secs}s) must exceed \
             the migration job's own replica_timeout_in_seconds ({job_timeout}s), or a \
             still-valid migration can be falsely reported as timed out: {workflow}"
    );
}

#[test]
fn azure_workflow_never_hardcodes_credentials() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("secrets."),
        "azure-deploy.yml must source credentials from GitHub Actions secrets, \
             never hardcode them: {content}"
    );
}

#[test]
fn azure_workflow_runs_migrations_before_updating_the_app() {
    // The generated production config sets auto_migrate_in_production =
    // false, so nothing else runs migrations; without this step, new
    // replicas would start against an unmigrated schema on any release
    // that includes a migration.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("az containerapp job start"),
        "azure-deploy.yml must start the one-shot migration job: {content}"
    );
    assert!(
        content.contains("AZURE_MIGRATE_JOB_NAME"),
        "azure-deploy.yml must reference the migration job by its Terraform output: {content}"
    );

    // Match the actual invocations, not prose in a comment.
    let job_pos = content
        .find("az containerapp job start \\")
        .expect("migration job start must be present");
    let deploy_pos = content
        .find("run: bash azure-cutover.sh")
        .expect("deploy step must be present");
    assert!(
        job_pos < deploy_pos,
        "the migration job must run BEFORE the app is updated to the new image: {content}"
    );
}

#[test]
fn azure_workflow_aborts_deploy_on_migration_failure() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    let migration_step = content
        .split("Run database migrations")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("a 'Run database migrations' step must exist");
    assert!(
        migration_step.contains("set -euo pipefail") || migration_step.contains("exit 1"),
        "the migration step must fail the job (and therefore never reach the deploy \
             step) when the job execution doesn't succeed: {migration_step}"
    );
}

#[test]
fn azure_workflow_sources_app_name_from_terraform_not_hardcoded() {
    // Editing `app_name` in terraform.tfvars renames the Container App, so
    // the workflow reads AZURE_APP_NAME from `terraform output app_name`
    // instead of a name baked in at scaffold time.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "My_Test_App");
    init(
        &dir,
        "My_Test_App",
        false,
        Target::AzureContainerApps,
        InWeb,
    )
    .unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("AZURE_APP_NAME"),
        "azure-deploy.yml must reference AZURE_APP_NAME: {content}"
    );
    assert!(
        content.contains("vars.AZURE_APP_NAME"),
        "AZURE_APP_NAME must be sourced from a repository variable \
             (terraform output app_name), not hardcoded: {content}"
    );
    assert!(
        !content.contains("My_Test_App") && !content.contains("my-test-app"),
        "azure-deploy.yml must not bake in any form of the project name as an \
             Azure resource identifier: {content}"
    );
    assert!(
        !content.contains("{{azure_app_name}}") && !content.contains("{{project_name}}"),
        "azure-deploy.yml must not contain unsubstituted placeholders: {content}"
    );
}

#[test]
fn azure_workflow_sanitizes_ref_name_for_docker_tag() {
    // Docker tags allow only [A-Za-z0-9_.-]. Refs can hold "/"
    // ("feature/login") and "+" ("v1.2.3+build"), so every other
    // character is mapped, not just "/".
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("tr -c 'A-Za-z0-9_.-' '-'"),
        "azure-deploy.yml must map every character outside Docker's tag charset \
             (not just \"/\") to \"-\": {content}"
    );
    assert!(
        !content.contains(":${GITHUB_REF_NAME}") && !content.contains(":$GITHUB_REF_NAME"),
        "no docker/az command may use the raw, unsanitized ref as an image tag: {content}"
    );
}

#[test]
fn azure_workflow_image_tag_never_starts_with_invalid_character() {
    // A Docker tag must start with [A-Za-z0-9_]. The `tr` mapping can leave
    // a leading "-" (a ref starting with "+"), which `docker build` rejects.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("sed -E 's/^[.-]+//'"),
        "azure-deploy.yml must strip a leading \".\"/\"-\" left by sanitization: {content}"
    );
    assert!(
        content.contains("[ -z \"$SAFE_REF\" ] && SAFE_REF=\"build\""),
        "azure-deploy.yml must fall back to a valid literal if stripping leaves an \
             empty ref (a ref made entirely of invalid characters): {content}"
    );
}

#[test]
fn azure_workflow_image_tag_is_unique_per_execution() {
    // The SHA separates commits on one branch. A re-run reuses ref and commit but
    // builds different bytes, so `GITHUB_RUN_ID` and `GITHUB_RUN_ATTEMPT` make the
    // tag unique per execution. New bytes under a tag Azure already has may not
    // create a revision, leaving the old binary on a migrated schema.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("${GITHUB_SHA:0:12}"),
        "the computed image tag must include the commit SHA: {content}"
    );
    assert!(
        content.contains("${GITHUB_RUN_ID}") && content.contains("${GITHUB_RUN_ATTEMPT}"),
        "the computed image tag must also include the run ID and run attempt, so \
             a re-run of the same trigger (same ref, same commit) never collides with \
             the original run's tag: {content}"
    );
    // Docker tags cap at 128 characters; the ref leaves room for the suffix.
    assert!(
        content.contains("cut -c1-80"),
        "the sanitized ref portion must leave headroom for the rest of the tag \
             within Docker's 128-character limit: {content}"
    );
}

#[test]
fn azure_workflow_serializes_overlapping_runs() {
    // Overlapping runs must not interleave: the older run's cutover could
    // land after the newer one and roll production back.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("concurrency:"),
        "azure-deploy.yml must define a concurrency group so overlapping runs \
             queue instead of racing: {content}"
    );
    assert!(
        content.contains("cancel-in-progress: false"),
        "cancel-in-progress must be false — killing a run mid-migration or \
             mid-cutover is worse than making the next run wait: {content}"
    );
}

#[test]
fn azure_workflow_guards_against_superseded_run_before_migrating() {
    // GitHub does not promise FIFO order for queued runs in a concurrency
    // group. A same-ref check misses two different tags (v1, then v2), so
    // the guard compares run_number, which grows in trigger order.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert!(
        content.contains("actions: read"),
        "azure-deploy.yml must grant actions: read to query other workflow runs: {content}"
    );
    assert!(
        content.contains("run_number > ${{ github.run_number }}"),
        "the guard must compare against other runs' run_number, not just whether \
             this run's own ref has moved: {content}"
    );
    // No status/conclusion filter: a newer run can migrate and then fail a
    // later step, and its top-level status cannot tell that apart from a
    // failure before migrating. Any newer run disqualifies this one.
    let guard_step = content
        .split("Abort if a newer run of this workflow exists")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("the run_number staleness guard step must be present");
    assert!(
        !guard_step.contains("in_progress")
            && !guard_step.contains("queued")
            && !guard_step.contains("conclusion"),
        "the guard must not filter by status or conclusion — any newer run_number \
             must disqualify this run regardless of outcome: {guard_step}"
    );

    let guard_pos = content
        .find("gh api")
        .expect("the run_number staleness guard must be present");
    let job_pos = content
        .find("az containerapp job start \\")
        .expect("migration job start must be present");
    let deploy_pos = content
        .find("run: bash azure-cutover.sh")
        .expect("deploy step must be present");
    assert!(
        guard_pos < job_pos && job_pos < deploy_pos,
        "the staleness guard must run BEFORE migration, which must run BEFORE \
             deploy: {content}"
    );
}

#[test]
fn init_without_force_errors_if_azure_workflow_file_exists() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    fs::write(dir.join(".github/workflows/azure-deploy.yml"), "existing").unwrap();
    let err = init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap_err();
    assert!(matches!(err, ReleaseError::FileExists(_)));
}

#[test]
fn azure_target_adds_terraform_gitignore_entries_when_missing() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".gitignore")).unwrap();
    for line in TERRAFORM_GITIGNORE_ENTRIES {
        assert!(
            content.lines().any(|l| l.trim() == *line),
            "azure target must add `{line}` to .gitignore: {content}"
        );
    }
}

#[test]
fn azure_target_gitignore_merge_preserves_existing_lines_and_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join(".gitignore"), "/target\n.env\n").unwrap();

    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let after_first = fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert!(after_first.contains("/target"), "{after_first}");
    assert!(after_first.contains(".env"), "{after_first}");
    for line in TERRAFORM_GITIGNORE_ENTRIES {
        assert!(
            after_first.lines().any(|l| l.trim() == *line),
            "{after_first}"
        );
    }

    // Re-running (e.g. under --force) must not duplicate entries.
    init(&dir, "my-app", true, Target::AzureContainerApps, InWeb).unwrap();
    let after_second = fs::read_to_string(dir.join(".gitignore")).unwrap();
    for line in TERRAFORM_GITIGNORE_ENTRIES {
        let count = after_second.lines().filter(|l| l.trim() == *line).count();
        assert_eq!(
            count, 1,
            "`{line}` must appear exactly once: {after_second}"
        );
    }
}

#[test]
fn azure_target_reasserts_a_gitignore_entry_negated_after_its_earlier_occurrence() {
    // Git applies the last matching rule, so a later "!terraform.tfvars"
    // makes the file trackable even though the pattern is present.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(
        dir.join(".gitignore"),
        "terraform.tfvars\nsome-other-line\n!terraform.tfvars\n",
    )
    .unwrap();

    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".gitignore")).unwrap();

    // The operator's negation stays...
    assert!(content.contains("!terraform.tfvars"), "{content}");
    // ...and the pattern is re-added after it, so it is the last rule.
    let after_negation = content.find("!terraform.tfvars").unwrap() + "!terraform.tfvars".len();
    assert!(
        content[after_negation..].contains("terraform.tfvars"),
        "terraform.tfvars must be re-added after the negation that defeated it: {content}"
    );
}

#[test]
fn azure_target_reasserts_entry_after_a_broader_wildcard_negation() {
    // "!*.tfvars" or "!*" un-ignore the file too. The merge does not match
    // globs, so any later negation is treated as applying to it.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join(".gitignore"), "terraform.tfvars\n!*.tfvars\n").unwrap();

    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".gitignore")).unwrap();

    let after_negation = content.find("!*.tfvars").unwrap() + "!*.tfvars".len();
    assert!(
        content[after_negation..].contains("terraform.tfvars"),
        "terraform.tfvars must be re-added after a broader wildcard negation too: \
             {content}"
    );
}

#[test]
fn azure_target_propagates_gitignore_read_errors_instead_of_clobbering_it() {
    // A read failure other than "not found" (invalid UTF-8, permission
    // denied) must not count as no file, or the merge overwrites the
    // operator's rules with only the Terraform entries.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join(".gitignore"), [0xFF, 0xFE, 0x00, 0xFF]).unwrap();

    let err = init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap_err();
    assert!(
        matches!(err, ReleaseError::Io(_)),
        "an unreadable .gitignore must surface as an I/O error, not be silently \
             replaced: {err}"
    );
    let raw = fs::read(dir.join(".gitignore")).unwrap();
    assert_eq!(raw, vec![0xFF, 0xFE, 0x00, 0xFF]);
}

#[test]
fn azure_target_gitignore_failure_leaves_no_partial_scaffold() {
    // The .gitignore merge is checked before any file is written. A partial
    // scaffold would make a retry without --force fail on its own files.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join(".gitignore"), [0xFF, 0xFE, 0x00, 0xFF]).unwrap();

    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap_err();

    for name in [
        "Dockerfile",
        ".dockerignore",
        "autumn.production.toml.example",
        "main.tf",
        "variables.tf",
        "outputs.tf",
        "terraform.tfvars.example",
        ".github/workflows/azure-deploy.yml",
    ] {
        assert!(
            !dir.join(name).exists(),
            "{name} must not exist after init() fails on the .gitignore merge \
                 (found a partial scaffold, which blocks retrying without --force)"
        );
    }
}

#[test]
fn non_azure_targets_do_not_modify_gitignore() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join(".gitignore"), "/target\n").unwrap();
    init(&dir, "my-app", false, Target::DockerCompose, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert_eq!(
        content, "/target\n",
        "non-azure targets must leave .gitignore untouched"
    );
}

#[test]
fn init_with_force_overwrites_nested_azure_workflow_file() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    fs::write(
        dir.join(".github/workflows/azure-deploy.yml"),
        "old content",
    )
    .unwrap();
    init(&dir, "my-app", true, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/azure-deploy.yml")).unwrap();
    assert_ne!(content, "old content");
}
