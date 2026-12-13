//! The GCP deploy workflow.

use super::*;

// ── gcp-cloud-run workflow ────────────────────────────────────────────────

#[test]
fn gcp_workflow_triggers_on_tag_push_and_manual_dispatch() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("tags:"),
        "gcp-deploy.yml must trigger on tag push: {content}"
    );
    assert!(
        content.contains("workflow_dispatch:"),
        "gcp-deploy.yml must also support manual dispatch: {content}"
    );
}

#[test]
fn gcp_workflow_authenticates_via_workload_identity_federation() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("google-github-actions/auth@v2"),
        "gcp-deploy.yml must authenticate via google-github-actions/auth: {content}"
    );
    assert!(
        content.contains("workload_identity_provider"),
        "gcp-deploy.yml must use Workload Identity Federation, not a static key: {content}"
    );
    assert!(
        !content.to_lowercase().contains("credentials_json"),
        "gcp-deploy.yml must not authenticate via a downloaded service-account key: \
             {content}"
    );
}

#[test]
fn gcp_workflow_selects_the_configured_target_project() {
    // WIF does not set gcloud's project. A deployer account in another
    // project (a shared CI project) would point every command there.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    let auth_step = content
        .split("uses: google-github-actions/auth@v2")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("the auth step must be present");
    assert!(
        auth_step.contains("project_id: ${{ vars.GCP_PROJECT_ID }}"),
        "the auth step must pass project_id so gcloud targets the configured \
             project, not wherever the deployer service account happens to live: \
             {auth_step}"
    );
}

#[test]
fn gcp_workflow_sets_up_gcloud_and_configures_docker_before_building() {
    // ubuntu-latest has no gcloud, and `docker push` to Artifact Registry
    // needs its credential helper.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    let auth_pos = content
        .find("google-github-actions/auth@v2")
        .expect("auth step must be present");
    let setup_pos = content
        .find("google-github-actions/setup-gcloud@v2")
        .expect("gcp-deploy.yml must set up the gcloud CLI");
    let configure_docker_pos = content
        .find("run: gcloud auth configure-docker")
        .expect("gcp-deploy.yml must configure Docker for Artifact Registry");
    let build_pos = content
        .find("docker build \\")
        .expect("build step must be present");
    assert!(
        auth_pos < setup_pos
            && setup_pos < configure_docker_pos
            && configure_docker_pos < build_pos,
        "auth, then gcloud setup, then Docker configuration must all precede the \
             build step: {content}"
    );
}

#[test]
fn gcp_workflow_builds_pushes_to_artifact_registry_and_deploys() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("docker build"),
        "gcp-deploy.yml must build the release image: {content}"
    );
    assert!(
        content.contains("docker push"),
        "gcp-deploy.yml must push to Artifact Registry: {content}"
    );
    assert!(
        content.contains("gcloud run services update"),
        "gcp-deploy.yml must deploy the new image to the Cloud Run service: {content}"
    );
}

#[test]
fn gcp_workflow_passes_git_provenance_build_args_to_docker() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    for arg in [
        "AUTUMN_BUILD_GIT_SHA",
        "AUTUMN_BUILD_GIT_SHA_SHORT",
        "AUTUMN_BUILD_GIT_BRANCH",
        "AUTUMN_BUILD_GIT_DIRTY",
        "AUTUMN_BUILD_TIMESTAMP",
    ] {
        assert!(
            content.contains(&format!("--build-arg {arg}=")),
            "gcp-deploy.yml's docker build must pass --build-arg {arg}: {content}"
        );
    }
}

#[test]
fn gcp_workflow_updates_migration_job_image_before_executing_it() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();

    let migration_step = content
        .split("Run database migrations")
        .nth(1)
        .and_then(|rest| rest.split("- name:").next())
        .expect("a 'Run database migrations' step must exist");

    let update_pos = migration_step
        .find("gcloud run jobs update")
        .expect("the migration job's image must be updated first");
    let execute_pos = migration_step
        .find("gcloud run jobs execute")
        .expect("`jobs execute` must follow to actually run the now-updated job");
    assert!(
        update_pos < execute_pos,
        "the job's image must be updated BEFORE it's executed: {migration_step}"
    );

    let update_block = &migration_step[update_pos..execute_pos];
    assert!(
        update_block.contains("--image"),
        "`jobs update` must be the one that carries --image: {update_block}"
    );

    let execute_block = &migration_step[execute_pos..];
    assert!(
        !execute_block.contains("--image"),
        "`jobs execute` must not carry --image: {execute_block}"
    );
    assert!(
        execute_block.contains("--wait"),
        "`jobs execute` must block until the execution finishes via --wait, so the \
             deploy step below never runs against an unmigrated schema: {execute_block}"
    );
}

#[test]
fn gcp_workflow_never_hardcodes_credentials() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("secrets."),
        "gcp-deploy.yml must source credentials from GitHub Actions secrets, never \
             hardcode them: {content}"
    );
}

#[test]
fn gcp_workflow_runs_migrations_before_updating_the_service() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    let migrate_pos = content
        .find("gcloud run jobs execute \"$GCP_MIGRATE_JOB_NAME\"")
        .expect("migration job execute must be present");
    let deploy_pos = content
        .find("gcloud run services update \"$GCP_SERVICE_NAME\"")
        .expect("deploy step must be present");
    assert!(
        migrate_pos < deploy_pos,
        "the migration job must run BEFORE the service is updated to the new image: \
             {content}"
    );
}

#[test]
fn gcp_workflow_sanitizes_ref_name_for_docker_tag() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("tr -c 'A-Za-z0-9_.-' '-'"),
        "gcp-deploy.yml must map every character outside Docker's tag charset to \"-\": \
             {content}"
    );
    assert!(
        !content.contains(":${GITHUB_REF_NAME}") && !content.contains(":$GITHUB_REF_NAME"),
        "no docker/gcloud command may use the raw, unsanitized ref as an image tag: \
             {content}"
    );
}

#[test]
fn gcp_workflow_image_tag_is_unique_per_execution() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("${GITHUB_SHA:0:12}"),
        "the computed image tag must include the commit SHA: {content}"
    );
    assert!(
        content.contains("${GITHUB_RUN_ID}") && content.contains("${GITHUB_RUN_ATTEMPT}"),
        "the computed image tag must also include the run ID and run attempt: {content}"
    );
}

#[test]
fn gcp_workflow_serializes_overlapping_runs() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("concurrency:"),
        "gcp-deploy.yml must define a concurrency group so overlapping runs queue \
             instead of racing: {content}"
    );
    assert!(
        content.contains("cancel-in-progress: false"),
        "cancel-in-progress must be false — killing a run mid-migration or \
             mid-cutover is worse than making the next run wait: {content}"
    );
}

#[test]
fn gcp_workflow_guards_against_superseded_run_before_migrating() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("actions: read"),
        "gcp-deploy.yml must grant actions: read to query other workflow runs: {content}"
    );
    assert!(
        content.contains("run_number > ${{ github.run_number }}"),
        "the guard must compare against other runs' run_number: {content}"
    );

    let guard_pos = content
        .find("gh api")
        .expect("the run_number staleness guard must be present");
    let migrate_pos = content
        .find("gcloud run jobs execute \"$GCP_MIGRATE_JOB_NAME\"")
        .expect("migration job execute must be present");
    let deploy_pos = content
        .find("gcloud run services update \"$GCP_SERVICE_NAME\"")
        .expect("deploy step must be present");
    assert!(
        guard_pos < migrate_pos && migrate_pos < deploy_pos,
        "the staleness guard must run BEFORE migration, which must run BEFORE \
             deploy: {content}"
    );
}

#[test]
fn gcp_workflow_documents_that_repo_variables_need_manual_resync() {
    // The GCP_* repository variables are a one-time copy of `terraform
    // output`. After an app_name/region change Terraform renames the
    // resources, but the variables keep the old names.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("not a live link to Terraform") && content.contains("manually re-run"),
        "gcp-deploy.yml's header comment must warn that the repository variables \
             are a manual snapshot that goes stale after an app_name/region change, \
             not something kept in sync automatically: {content}"
    );
}

#[test]
fn gcp_workflow_sources_service_name_from_terraform_not_hardcoded() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "My_Test_App");
    init(&dir, "My_Test_App", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".github/workflows/gcp-deploy.yml")).unwrap();
    assert!(
        content.contains("vars.GCP_SERVICE_NAME"),
        "GCP_SERVICE_NAME must be sourced from a repository variable (terraform \
             output service_name), not hardcoded: {content}"
    );
    assert!(
        !content.contains("My_Test_App") && !content.contains("my-test-app"),
        "gcp-deploy.yml must not bake in any form of the project name as a GCP \
             resource identifier: {content}"
    );
    assert!(
        !content.contains("{{project_name}}"),
        "gcp-deploy.yml must not contain unsubstituted placeholders: {content}"
    );
}
