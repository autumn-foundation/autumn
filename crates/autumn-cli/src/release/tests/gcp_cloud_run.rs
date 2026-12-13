//! The `gcp-cloud-run` target.

use super::*;

// ── --target=gcp-cloud-run ───────────────────────────────────────────────

#[test]
fn gcp_cloud_run_target_creates_all_expected_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    for name in [
        "main.tf",
        "variables.tf",
        "outputs.tf",
        "terraform.tfvars.example",
        ".github/workflows/gcp-deploy.yml",
    ] {
        assert!(
            dir.join(name).is_file(),
            "{name} must be created for --target=gcp-cloud-run"
        );
    }
    assert!(dir.join("Dockerfile").is_file());
    assert!(dir.join(".dockerignore").is_file());
    assert!(dir.join("autumn.production.toml.example").is_file());
}

#[test]
fn gcp_cloud_run_target_returns_nested_workflow_path_in_created_list() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    let files = init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    assert!(
        files
            .iter()
            .any(|f| f == ".github/workflows/gcp-deploy.yml"),
        "created-files list must include the nested workflow path: {files:?}"
    );
}

#[test]
fn default_target_does_not_create_gcp_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    for name in [
        "main.tf",
        "variables.tf",
        "outputs.tf",
        "terraform.tfvars.example",
        ".github/workflows/gcp-deploy.yml",
    ] {
        assert!(
            !dir.join(name).exists(),
            "{name} must NOT be created for the default target"
        );
    }
}

#[test]
fn gcp_main_tf_has_artifact_registry_and_cloud_run_service() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_artifact_registry_repository"),
        "main.tf must provision an Artifact Registry repository: {content}"
    );
    assert!(
        content.contains("resource \"google_cloud_run_v2_service\""),
        "main.tf must provision the Cloud Run service: {content}"
    );
}

#[test]
fn gcp_main_tf_has_cloud_sql_with_private_ip_only() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_sql_database_instance"),
        "main.tf must provision a Cloud SQL PostgreSQL instance: {content}"
    );
    let ip_config = content
        .split("ip_configuration {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("main.tf must declare an ip_configuration block");
    assert!(
        ip_config.contains("ipv4_enabled") && ip_config.contains("false"),
        "Cloud SQL must not have a public IPv4 address — private IP only via the \
             VPC connector: {ip_config}"
    );
    assert!(
        ip_config.contains("private_network"),
        "Cloud SQL's ip_configuration must set private_network: {ip_config}"
    );
}

#[test]
fn gcp_main_tf_has_vpc_access_connector_wired_into_cloud_run() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_vpc_access_connector"),
        "main.tf must provision a Serverless VPC Access connector: {content}"
    );
    assert!(
        content.contains("google_vpc_access_connector.this.id"),
        "the Cloud Run service must reference the VPC connector: {content}"
    );
    assert!(
        content.contains("egress    = \"PRIVATE_RANGES_ONLY\"")
            || content.contains("egress = \"PRIVATE_RANGES_ONLY\""),
        "vpc_access egress should stay scoped to private ranges so general internet \
             egress doesn't route through the connector: {content}"
    );
}

#[test]
fn gcp_vpc_connector_name_respects_the_weighted_21_char_limit() {
    // Serverless VPC Access connector names must be under 21 characters, and each
    // hyphen counts as two (Google's docs; the provider does not check it). A
    // 10-letter base plus "-connector" is already 21, so the base drops hyphens and
    // is capped at 9.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains(
            "connector_name_safe = substr(replace(local.app_name_hyphenated, \"-\", \"\"), 0, 9)"
        ),
        "connector_name_safe must strip hyphens from the base before capping it (so \
             weighted length equals raw length), and cap the hyphen-free base at 9 \
             characters — 9 (base) + 11 (the \"-connector\" suffix's weighted length: \
             2 for its hyphen + 9 for \"connector\") = 20, just under the 21-character \
             weighted limit: {content}"
    );
}

#[test]
fn gcp_main_tf_vpc_network_waits_for_compute_api_activation() {
    // The network references nothing from google_project_service.apis, so
    // without depends_on it can race API enablement on a fresh project.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let network_block = content
        .split("resource \"google_compute_network\" \"this\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the google_compute_network resource");
    assert!(
        network_block.contains("depends_on")
            && network_block.contains("google_project_service.apis"),
        "google_compute_network.this must depend on google_project_service.apis: \
             {network_block}"
    );
}

#[test]
fn gcp_redis_instance_name_stays_under_memorystores_40_char_limit() {
    // app_name_safe is capped at 40, Memorystore's limit, so the "-redis"
    // suffix needs a base capped at 34.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("redis_name_safe = trim(substr(local.app_name_hyphenated, 0, 34)"),
        "main.tf must derive a length-bounded local for the Redis instance name, \
             capped so the fixed \"-redis\" suffix still fits under Memorystore's \
             40-character limit: {content}"
    );
    assert!(
        content.contains("\"${local.redis_name_safe}-redis\""),
        "the Redis instance must use the length-bounded local, not app_name_safe \
             directly: {content}"
    );
}

#[test]
fn gcp_service_account_waits_for_iam_api_activation() {
    // The service account references nothing from google_project_service.apis,
    // so without depends_on a fresh project fails with SERVICE_DISABLED.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let sa_block = content
        .split("resource \"google_service_account\" \"cloud_run\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the google_service_account resource");
    assert!(
        sa_block.contains("depends_on") && sa_block.contains("google_project_service.apis"),
        "google_service_account.cloud_run must depend on \
             google_project_service.apis: {sa_block}"
    );
}

#[test]
fn gcp_main_tf_postgres_database_name_is_length_bounded() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let raw_local_line = content
        .lines()
        .find(|l| l.trim_start().starts_with("postgres_database_name_raw"))
        .expect("main.tf must declare a postgres_database_name_raw local");
    assert!(
        raw_local_line.contains("substr(") && raw_local_line.contains(", 63)"),
        "the Postgres database name must be truncated to 63 characters: {raw_local_line}"
    );
}

#[test]
fn gcp_main_tf_postgres_database_name_avoids_reserved_names() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    for reserved in ["postgres", "cloudsqladmin", "template0", "template1"] {
        assert!(
            content.contains(&format!("\"{reserved}\"")),
            "the reserved-name guard must list {reserved:?}: {content}"
        );
    }
    let database_name_local = content
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("postgres_database_name ="))
        .take_while(|l| !l.trim_start().starts_with('}'))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        database_name_local.contains("contains(") && database_name_local.contains("_prod"),
        "postgres_database_name must fall back to a suffixed name when the \
             sanitized value collides with a reserved database name: {content}"
    );
}

#[test]
fn gcp_main_tf_has_secret_manager_with_database_and_signing_secrets() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_secret_manager_secret"),
        "main.tf must provision Secret Manager secrets: {content}"
    );
    assert!(
        content.contains("AUTUMN_DATABASE__PRIMARY_URL"),
        "main.tf must wire the primary DB URL env var from Secret Manager: {content}"
    );
    assert!(
        content.contains("AUTUMN_SECURITY__SIGNING_SECRET"),
        "main.tf must wire the signing secret env var from Secret Manager: {content}"
    );
}

#[test]
fn gcp_main_tf_secret_refs_pin_the_created_version_not_latest() {
    // Cloud Run resolves a `secret_key_ref` version once per revision. With
    // "latest", a Terraform rotation is no diff in the service spec, so no revision
    // rolls out and the fleet keeps the old value. Pinning `.version` makes a
    // rotation a diff.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        !content.contains("version = \"latest\""),
        "no secret_key_ref may pin to the \"latest\" alias — Cloud Run only \
             resolves it once per revision, so a Terraform-driven secret rotation \
             would silently fail to roll out to already-running instances: {content}"
    );
    for version_ref in [
        "version = google_secret_manager_secret_version.database_url.version",
        "version = google_secret_manager_secret_version.signing_secret.version",
        "version = google_secret_manager_secret_version.redis_url[0].version",
    ] {
        assert!(
            content.contains(version_ref),
            "main.tf must pin every secret_key_ref to its version resource's \
                 `.version` attribute: expected to find `{version_ref}`: {content}"
        );
    }
}

#[test]
fn gcp_database_url_secret_version_waits_for_sql_user_password_update() {
    // Cloud SQL keeps the password on `google_sql_user.this`, not on the instance
    // the URL references. Without depends_on, a rotation can publish the secret
    // version, and roll out a revision, before Cloud SQL accepts the new password.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let secret_version_block = content
        .split("resource \"google_secret_manager_secret_version\" \"database_url\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the database_url secret version resource");
    assert!(
        secret_version_block.contains("depends_on")
            && secret_version_block.contains("google_sql_user.this"),
        "google_secret_manager_secret_version.database_url must depend on \
             google_sql_user.this so a password rotation updates Cloud SQL before the \
             secret version (and the Cloud Run revision it triggers) picks up the new \
             value: {secret_version_block}"
    );
}

#[test]
fn gcp_main_tf_secret_access_is_scoped_per_secret_not_project_wide() {
    // A project-wide secretAccessor grant would let a compromised container
    // read every secret in the project.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_secret_manager_secret_iam_member"),
        "secret access must be granted per-secret via \
             google_secret_manager_secret_iam_member: {content}"
    );
    assert!(
        !content.contains("google_project_iam_member\" \"secret"),
        "must not grant a project-wide secretAccessor role: {content}"
    );
}

#[test]
fn gcp_main_tf_wires_trusted_hosts_so_prod_actually_binds() {
    // Under AUTUMN_PROFILE=prod an empty trusted-hosts list exits at boot,
    // so without it the real deploy crash-loops.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS"),
        "main.tf must set AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS on the Cloud Run \
             service: {content}"
    );
    assert!(
        content.contains("local.service_url_host"),
        "the trusted host must be derived from local.service_url_host (known at \
             plan time from the project number), not require a second apply: {content}"
    );
    assert!(
        content.contains("data.google_project.this.number"),
        "service_url_host must be derived from the project NUMBER (Cloud Run's \
             default URL format), not the project ID: {content}"
    );
}

#[test]
fn gcp_main_tf_grants_public_invoker_access() {
    // Cloud Run requires IAM-authenticated invocations by default; without
    // an allUsers invoker grant every browser request gets 403.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_cloud_run_v2_service_iam_member"),
        "main.tf must grant an IAM invoker binding on the Cloud Run service: {content}"
    );
    assert!(
        content.contains("roles/run.invoker") && content.contains("allUsers"),
        "main.tf must grant roles/run.invoker to allUsers for public ingress: {content}"
    );
}

#[test]
fn gcp_main_tf_service_account_scoped_to_cloudsql_client_not_broader() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_service_account"),
        "main.tf must provision a dedicated runtime service account: {content}"
    );
    assert!(
        content.contains("roles/cloudsql.client"),
        "the runtime service account must be granted roles/cloudsql.client: {content}"
    );
    assert!(
        !content.contains("roles/editor") && !content.contains("roles/owner"),
        "the runtime service account must never be granted a broad primitive role: \
             {content}"
    );
}

#[test]
fn gcp_main_tf_has_one_shot_migration_job() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_cloud_run_v2_job") && content.contains("\"migrate\""),
        "main.tf must provision a one-shot Cloud Run Job for migrations: {content}"
    );
    assert!(
        content.contains("autumn migrate"),
        "the migration job must run `autumn migrate`: {content}"
    );
}

#[test]
fn gcp_main_tf_redis_api_is_gated_behind_enable_redis_cache() {
    // Core resources depend on the whole google_project_service.apis set,
    // so an always-on Redis API would fail the apply wherever a policy
    // disallows Redis, even with enable_redis_cache false.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("var.enable_redis_cache ? [\"redis.googleapis.com\"] : []"),
        "redis.googleapis.com must only be added to required_apis when \
             enable_redis_cache is true: {content}"
    );
}

#[test]
fn gcp_main_tf_psa_range_is_explicit_and_wont_collide_with_connector_cidr() {
    // An auto-allocated PSA /16 could contain the connector's CIDR and fail
    // one of the two creations with an overlap error.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let psa_block = content
        .split("resource \"google_compute_global_address\" \"private_service_access\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the private_service_access resource");
    assert!(
        psa_block.contains("address       = \"10.100.0.0\""),
        "the PSA range must be pinned to an explicit address, not left for \
             Google to auto-allocate: {psa_block}"
    );
    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    let default_line = variables_tf
        .lines()
        .skip_while(|l| !l.contains("variable \"vpc_connector_cidr\""))
        .find(|l| l.trim_start().starts_with("default"))
        .expect("vpc_connector_cidr must declare a default");
    assert!(
        default_line.contains("10.8.0.0/28"),
        "the default connector CIDR must not have silently changed to \
             something that could overlap the pinned 10.100.0.0/16 PSA range: \
             {default_line}"
    );
}

#[test]
fn gcp_main_tf_redis_is_off_by_default_and_gated() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        main_tf.contains("google_redis_instance"),
        "main.tf must provision an optional Memorystore Redis instance: {main_tf}"
    );
    assert!(
        main_tf.contains("var.enable_redis_cache ? 1 : 0"),
        "the Redis instance must be gated behind enable_redis_cache via count: {main_tf}"
    );

    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    let default_line = variables_tf
        .lines()
        .skip_while(|l| !l.contains("variable \"enable_redis_cache\""))
        .find(|l| l.trim_start().starts_with("default"))
        .expect("enable_redis_cache must declare a default");
    assert!(
        default_line.contains("false"),
        "enable_redis_cache must default to false: {default_line}"
    );
}

#[test]
fn gcp_main_tf_wires_redis_env_vars_into_cloud_run_service() {
    // The cache uses Redis only through these two env vars; without them the
    // paid Memorystore instance sits unused.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("AUTUMN_CACHE__BACKEND"),
        "main.tf must wire AUTUMN_CACHE__BACKEND into the Cloud Run service when \
             Redis is enabled: {content}"
    );
    assert!(
        content.contains("AUTUMN_CACHE__REDIS__URL")
            && content.contains("google_secret_manager_secret.redis_url[0].secret_id"),
        "main.tf must wire AUTUMN_CACHE__REDIS__URL from the redis_url secret: {content}"
    );
}

#[test]
fn gcp_main_tf_has_private_services_access_peering_for_cloud_sql() {
    // Cloud SQL's (and Redis's) private IP depends entirely on this
    // peering; ip_configuration alone doesn't provision it.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_compute_global_address") && content.contains("VPC_PEERING"),
        "main.tf must reserve a VPC peering range for private services access: \
             {content}"
    );
    assert!(
        content.contains("google_service_networking_connection"),
        "main.tf must establish the private services access peering connection: \
             {content}"
    );
}

#[test]
fn gcp_main_tf_enables_required_apis() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("google_project_service"),
        "main.tf must enable the GCP APIs this scaffold's resources depend on, so a \
             fresh project works without a manual `gcloud services enable` step: {content}"
    );
    for api in [
        "run.googleapis.com",
        "sqladmin.googleapis.com",
        "secretmanager.googleapis.com",
        "vpcaccess.googleapis.com",
        "artifactregistry.googleapis.com",
        "servicenetworking.googleapis.com",
        // The VPC and global address are Compute Engine resources.
        "compute.googleapis.com",
        // The Cloud Run service account fails with SERVICE_DISABLED without it.
        "iam.googleapis.com",
        // data.google_project.this reads through this API at plan time.
        "cloudresourcemanager.googleapis.com",
    ] {
        assert!(
            content.contains(api),
            "main.tf must enable {api}: {content}"
        );
    }
}

#[test]
fn gcp_main_tf_project_data_source_waits_for_resourcemanager_api_activation() {
    // Terraform reads a data source at plan time, before the APIs are
    // enabled, so a fresh project fails with SERVICE_DISABLED. depends_on
    // defers the read until the APIs are applied.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let project_data_block = content
        .split("data \"google_project\" \"this\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the google_project data source");
    assert!(
        project_data_block.contains("depends_on")
            && project_data_block.contains("google_project_service.apis"),
        "data.google_project.this must depend on google_project_service.apis: \
             {project_data_block}"
    );
}

#[test]
fn gcp_main_tf_redis_avoids_a_tls_mode_the_client_cant_verify() {
    // SERVER_AUTHENTICATION uses a private, per-instance CA, and
    // RedisCache::connect cannot trust a custom CA, so a rediss:// URL would
    // never connect. Traffic stays in the private VPC; AUTH-only is used.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("transit_encryption_mode = \"DISABLED\""),
        "google_redis_instance must not claim SERVER_AUTHENTICATION — the client \
             can't verify Memorystore's private CA: {content}"
    );
    assert!(
        content.contains("auth_enabled            = true"),
        "google_redis_instance must still require AUTH: {content}"
    );
    let redis_url_version = content
        .split("resource \"google_secret_manager_secret_version\" \"redis_url\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the redis_url secret version");
    assert!(
        redis_url_version.contains("\"redis://:"),
        "the derived redis_url secret must use the redis:// scheme, matching \
             transit_encryption_mode = DISABLED, not rediss://: {redis_url_version}"
    );
}

#[test]
fn gcp_scale_defaults_match_the_issue() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    for (var_name, expected) in [("min_instances", "1"), ("max_instances", "10")] {
        let default_line = variables_tf
            .lines()
            .skip_while(|l| !l.contains(&format!("variable \"{var_name}\"")))
            .find(|l| l.trim_start().starts_with("default"))
            .unwrap_or_else(|| panic!("{var_name} must declare a default"));
        assert!(
            default_line.contains(expected),
            "{var_name} must default to {expected}: {default_line}"
        );
    }

    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        main_tf.contains("max_instance_request_concurrency = 80"),
        "main.tf must set concurrency to 80 requests per instance (Cloud Run's own \
             default, made explicit and tunable): {main_tf}"
    );
}

#[test]
fn gcp_variables_tf_documents_db_tier_connection_budget_vs_max_instances() {
    // db-f1-micro allows about 25 connections. With pool_size=10 and
    // max_instances=10, scale-out exhausts it long before max_instances.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    assert!(
        variables_tf.contains("max_connections") && variables_tf.contains("pool_size"),
        "variables.tf must document the relationship between db_tier's \
             max_connections ceiling and max_instances * pool_size, so operators know \
             to resize db_tier before scaling out in production: {variables_tf}"
    );
}

#[test]
fn gcp_main_tf_documents_always_allocated_cpu_option() {
    // cpu_idle = true allocates CPU only during requests. The
    // always-allocated option stays commented out for latency-sensitive
    // workloads (#1280).
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let resources_block = content
        .split("resources {")
        .nth(1)
        .and_then(|rest| rest.split("\n      }").next())
        .expect("the Cloud Run service container must declare a resources block");
    assert!(
        resources_block.contains("cpu_idle = true"),
        "cpu_idle must default to true (cost-optimized, scale-to-zero-friendly): \
             {resources_block}"
    );
    assert!(
        resources_block
            .lines()
            .any(|l| l.trim_start().starts_with("# cpu_idle = false")),
        "an always-allocated-CPU option (cpu_idle = false) must be present, \
             commented out, for latency-sensitive workloads: {resources_block}"
    );
}

#[test]
fn gcp_secrets_have_no_default_and_are_sensitive() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("variables.tf")).unwrap();
    for var_name in ["database_admin_password", "signing_secret"] {
        let block = content
            .split(&format!("variable \"{var_name}\""))
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .unwrap_or_else(|| panic!("variables.tf must declare {var_name}"));
        assert!(
            block.contains("sensitive") && block.contains("true"),
            "{var_name} must be marked sensitive: {block}"
        );
        assert!(
            !block.contains("default"),
            "{var_name} must have no default value: {block}"
        );
    }
}

#[test]
fn gcp_no_committed_secret_literals() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let tfvars = fs::read_to_string(dir.join("terraform.tfvars.example")).unwrap();
    // The documented placeholder is a commented-out line; only a non-comment
    // assignment would commit a secret.
    for line in tfvars.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        assert!(
            !trimmed.starts_with("database_admin_password")
                && !trimmed.starts_with("signing_secret"),
            "terraform.tfvars.example must not assign the secret variables directly \
                 on a non-comment line: {line:?} in {tfvars}"
        );
    }
    assert!(
        tfvars.contains("TF_VAR_database_admin_password")
            && tfvars.contains("TF_VAR_signing_secret"),
        "terraform.tfvars.example must document the TF_VAR_* env var pattern instead: \
             {tfvars}"
    );
}

#[test]
fn gcp_target_adds_terraform_gitignore_entries() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
    for pattern in [
        ".terraform/",
        "*.tfstate",
        "*.tfstate.*",
        "terraform.tfvars",
    ] {
        assert!(
            gitignore.contains(pattern),
            ".gitignore must contain {pattern:?} for the gcp-cloud-run target: {gitignore}"
        );
    }
}

#[test]
fn gcp_dockerignore_excludes_terraform_state() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".dockerignore")).unwrap();
    for pattern in [".terraform/", "*.tfstate", "terraform.tfvars"] {
        assert!(
            content.contains(pattern),
            ".dockerignore must exclude {pattern:?} so terraform.tfstate is never sent \
                 to the Docker build context: {content}"
        );
    }
}

#[test]
fn gcp_outputs_tf_declares_expected_outputs_with_no_unsubstituted_placeholders() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-blog");
    init(&dir, "my-blog", false, Target::GcpCloudRun, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("outputs.tf")).unwrap();
    for output in [
        "service_url",
        "service_name",
        "artifact_registry_repository_url",
        "migrate_job_name",
        "service_account_email",
        "project_id",
    ] {
        assert!(
            content.contains(&format!("output \"{output}\"")),
            "outputs.tf must declare output {output:?}: {content}"
        );
    }
    assert!(
        content.contains("my-blog"),
        "outputs.tf must substitute the project name: {content}"
    );
    assert!(
        !content.contains("{{"),
        "outputs.tf must not contain unsubstituted placeholders: {content}"
    );
}

#[test]
fn init_without_force_errors_if_gcp_workflow_file_exists() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    fs::write(dir.join(".github/workflows/gcp-deploy.yml"), "existing").unwrap();
    let err = init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap_err();
    assert!(matches!(err, ReleaseError::FileExists(_)));
}

#[test]
fn gcp_target_gitignore_merge_is_idempotent_on_repeat_init() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::GcpCloudRun, InWeb).unwrap();
    init(&dir, "my-app", true, Target::GcpCloudRun, InWeb).unwrap();
    let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
    let terraform_dir_count = gitignore
        .lines()
        .filter(|l| l.trim() == ".terraform/")
        .count();
    assert_eq!(
        terraform_dir_count, 1,
        "re-running init with --force must not duplicate gitignore entries: {gitignore}"
    );
}
