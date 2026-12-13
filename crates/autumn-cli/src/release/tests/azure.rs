//! The `azure-container-apps` target and its Terraform.

use super::*;

// ── --target=azure-container-apps ─────────────────────────────────────────

#[test]
fn azure_target_creates_all_expected_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    for name in [
        "main.tf",
        "variables.tf",
        "outputs.tf",
        "terraform.tfvars.example",
        ".github/workflows/azure-deploy.yml",
        "azure-cutover.sh",
    ] {
        assert!(
            dir.join(name).is_file(),
            "{name} must be created for --target=azure-container-apps"
        );
    }
    // Base scaffolding is still emitted alongside the Azure-specific files.
    assert!(dir.join("Dockerfile").is_file());
    assert!(dir.join(".dockerignore").is_file());
    assert!(dir.join("autumn.production.toml.example").is_file());
}

#[test]
fn azure_target_returns_nested_workflow_path_in_created_list() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    let files = init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    assert!(
        files
            .iter()
            .any(|f| f == ".github/workflows/azure-deploy.yml"),
        "created-files list must include the nested workflow path: {files:?}"
    );
}

#[test]
fn default_target_does_not_create_azure_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    for name in [
        "main.tf",
        "variables.tf",
        "outputs.tf",
        "terraform.tfvars.example",
        ".github/workflows/azure-deploy.yml",
    ] {
        assert!(
            !dir.join(name).exists(),
            "{name} must NOT be created for the default target"
        );
    }
}

#[test]
fn main_tf_has_resource_group_and_registry() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("azurerm_resource_group"),
        "main.tf must provision a resource group: {content}"
    );
    assert!(
        content.contains("azurerm_container_registry"),
        "main.tf must provision an Azure Container Registry: {content}"
    );
}

#[test]
fn main_tf_has_container_app_environment_and_service() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("azurerm_container_app_environment"),
        "main.tf must provision a Container Apps environment: {content}"
    );
    assert!(
        content.contains("resource \"azurerm_container_app\""),
        "main.tf must provision the Container App service: {content}"
    );
}

#[test]
fn main_tf_has_postgres_flexible_server() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("azurerm_postgresql_flexible_server"),
        "main.tf must provision Azure Database for PostgreSQL Flexible Server: {content}"
    );
}

#[test]
fn main_tf_postgres_server_does_not_hardcode_availability_zone() {
    // Not every region offers Postgres Flexible Server zone 1, so a hardcoded `zone` fails
    // `terraform apply` there. Omitting it lets Azure choose.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let server_block = content
        .split("resource \"azurerm_postgresql_flexible_server\" \"this\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the postgresql_flexible_server resource");
    // Match a `zone` attribute, not the word: the resource's comment mentions it.
    assert!(
        !server_block.lines().any(|l| {
            let t = l.trim_start();
            !t.starts_with('#') && t.starts_with("zone ")
        }),
        "the Postgres Flexible Server must not pin an availability zone: {server_block}"
    );
}

#[test]
fn main_tf_postgres_database_name_is_length_bounded() {
    // Postgres identifiers are capped at 63 bytes; a valid Cargo package name can be longer.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let db_block = content
        .split("resource \"azurerm_postgresql_flexible_server_database\" \"this\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the postgresql_flexible_server_database resource");
    let name_line = db_block
        .lines()
        .find(|l| l.trim_start().starts_with("name"))
        .expect("the database resource must set a name");
    assert!(
        name_line.contains("local.postgres_database_name"),
        "the database resource must use the bounded/reserved-name-guarded local: {name_line}"
    );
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
fn main_tf_postgres_database_name_avoids_reserved_names() {
    // A Flexible Server already has the databases "postgres", "azure_maintenance",
    // "azure_sys", "template0" and "template1". A package named one of those (or "azure-sys",
    // which sanitizes to "azure_sys") must not collide, or `terraform apply` fails.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    for reserved in [
        "postgres",
        "azure_maintenance",
        "azure_sys",
        "template0",
        "template1",
    ] {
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
fn main_tf_has_key_vault_with_database_and_signing_secrets() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("azurerm_key_vault"),
        "main.tf must provision a Key Vault secrets store: {content}"
    );
    assert!(
        content.contains("AUTUMN_DATABASE__PRIMARY_URL"),
        "main.tf must wire the primary DB URL env var from Key Vault: {content}"
    );
    assert!(
        content.contains("AUTUMN_SECURITY__SIGNING_SECRET"),
        "main.tf must wire the signing secret env var from Key Vault: {content}"
    );
}

#[test]
fn main_tf_wires_trusted_hosts_so_prod_actually_binds() {
    // Under AUTUMN_PROFILE=prod an empty `security.trusted_hosts.hosts` makes the app exit at
    // boot, so without this the container crash-loops instead of serving.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS"),
        "main.tf must set AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS on the Container \
             App: {content}"
    );
    assert!(
        content.contains("azurerm_container_app_environment.this.default_domain"),
        "the trusted host must be derived from the environment's default_domain \
             (known before the app is created), not the app's own \
             latest_revision_fqdn (which would be a circular self-reference): {content}"
    );
}

#[test]
fn main_tf_grants_key_vault_access_to_terraform_identity() {
    // Access-policy Key Vaults grant no data-plane access by default, even to subscription
    // Owners, so without a policy for Terraform's caller `terraform apply` gets a 403 on the
    // secrets.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("data.azurerm_client_config.current.object_id"),
        "main.tf must grant Key Vault access to Terraform's own caller \
             identity (data.azurerm_client_config.current.object_id), not \
             just the container app's identity: {content}"
    );
}

#[test]
fn main_tf_acr_pull_role_assignment_skips_aad_check() {
    // The AcrPull grant targets an identity the same apply just created, and Entra ID
    // replication lag can fail it with PrincipalNotFound. skip_service_principal_aad_check
    // covers that case; a user-assigned identity is backed by a service principal.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let role_assignment = content
        .split("resource \"azurerm_role_assignment\" \"acr_pull\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare the acr_pull role assignment");
    assert!(
        role_assignment.contains("skip_service_principal_aad_check = true"),
        "the AcrPull role assignment on the freshly-created identity must set \
             skip_service_principal_aad_check to avoid an intermittent \
             PrincipalNotFound failure from AAD replication lag: {role_assignment}"
    );
}

#[test]
fn main_tf_key_vault_name_never_exceeds_azure_length_limit() {
    // Key Vault names are capped at 24 characters. Read the substr() bound and random_id
    // byte_length from the template and check the worst-case name (prefix + "kv" + hex suffix).
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();

    let substr_bound: usize = content
        .split("substr(local.app_name_alnum, 0, ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .and_then(|n| n.trim().parse().ok())
        .expect("main.tf must call substr(local.app_name_alnum, 0, N) for the vault name");
    let byte_length: usize = content
        .split("byte_length = ")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .and_then(|n| n.trim().parse().ok())
        .expect("main.tf must declare random_id.suffix's byte_length");
    let hex_len = byte_length * 2;
    let worst_case_len = substr_bound + "kv".len() + hex_len;
    assert!(
        worst_case_len <= 24,
        "worst-case Key Vault name is {worst_case_len} chars (substr={substr_bound} + \
             \"kv\" + {hex_len} hex chars), exceeding Azure's 24-char limit: {content}"
    );
}

#[test]
fn main_tf_sanitizes_names_consistently_via_shared_local() {
    // Postgres and Redis names use the same sanitized local as ACR/Key Vault: a Cargo package
    // name may contain underscores or uppercase, which those names reject.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();

    let postgres_block = content
        .split("resource \"azurerm_postgresql_flexible_server\" \"this\"")
        .nth(1)
        .unwrap();
    let postgres_name_line = postgres_block
        .lines()
        .find(|l| l.trim_start().starts_with("name"))
        .unwrap();
    assert!(
        postgres_name_line.contains("local.app_name_alnum"),
        "Postgres server name must use the sanitized local: {postgres_name_line}"
    );

    let redis_block = content
        .split("resource \"azurerm_redis_cache\" \"this\"")
        .nth(1)
        .unwrap();
    let redis_name_line = redis_block
        .lines()
        .find(|l| l.trim_start().starts_with("name"))
        .unwrap();
    assert!(
        redis_name_line.contains("local.app_name_alnum"),
        "Redis cache name must use the sanitized local: {redis_name_line}"
    );
}

#[test]
fn main_tf_derives_database_url_from_created_postgres_server() {
    // One `terraform apply` must be enough: the connection string comes from the server this
    // apply creates, not a separate `var.database_url` input.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("azurerm_postgresql_flexible_server.this.fqdn"),
        "main.tf must derive the database URL from the Postgres server's own FQDN: {content}"
    );
    assert!(
        !content.contains("var.database_url"),
        "main.tf must not reference a database_url variable: {content}"
    );
}

#[test]
fn main_tf_postgres_admin_login_is_alphanumeric() {
    // Flexible Server accepts only letters and digits in administrator_login. The server and
    // the database_url secret must share one local so they cannot drift.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();

    let login_local_line = content
        .lines()
        .find(|l| l.trim_start().starts_with("postgres_admin_login"))
        .expect("main.tf must declare a postgres_admin_login local");
    let login_value = login_local_line
        .split('=')
        .nth(1)
        .unwrap()
        .trim()
        .trim_matches('"');
    assert!(
        !login_value.is_empty() && login_value.chars().all(|c| c.is_ascii_alphanumeric()),
        "postgres_admin_login must be alphanumeric-only, got {login_value:?}: \
             {login_local_line}"
    );

    let admin_login_attr = content
        .lines()
        .find(|l| l.trim_start().starts_with("administrator_login"))
        .expect("main.tf must set administrator_login on the Postgres server");
    assert!(
        admin_login_attr.contains("local.postgres_admin_login"),
        "the Postgres server resource must set administrator_login from \
             local.postgres_admin_login: {admin_login_attr}"
    );
    assert!(
        content.contains("postgres://${local.postgres_admin_login}:"),
        "the database_url secret must reuse the same admin-login local as the \
             server resource, not a separately hardcoded username: {content}"
    );
}

#[test]
fn main_tf_container_apps_family_resources_use_sanitized_name() {
    // Log Analytics and the Container Apps resources allow lowercase alphanumerics and hyphens,
    // so they use `local.app_name_safe`: `app_name_alnum` strips hyphens, and raw
    // `var.app_name` may hold underscores or uppercase.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();

    for resource in [
        "azurerm_log_analytics_workspace\" \"this",
        "azurerm_container_app_environment\" \"this",
        "azurerm_container_app\" \"this",
        "azurerm_container_app_job\" \"migrate",
    ] {
        let block = content
            .split(&format!("resource \"{resource}\""))
            .nth(1)
            .unwrap_or_else(|| panic!("main.tf must declare resource \"{resource}\": {content}"));
        let name_line = block
            .lines()
            .find(|l| l.trim_start().starts_with("name"))
            .unwrap_or_else(|| panic!("{resource} must set a name: {block}"));
        assert!(
            name_line.contains("local.app_name_safe"),
            "{resource} must use the sanitized local.app_name_safe, not raw \
                 var.app_name or a literal project name: {name_line}"
        );
    }

    assert!(
        !content.contains("\"{{project_name}}\""),
        "main.tf must not hardcode the raw (unsanitized) project name as a \
             resource identifier: {content}"
    );
}

#[test]
fn main_tf_app_name_safe_collapses_and_trims_hyphens() {
    // Mapping each invalid character to "-" turns "my__app" into "my--app" and "my-" into a
    // name ending in a hyphen; both are invalid. The locals must collapse hyphen runs and trim
    // the ends.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let locals_block = content
        .split("locals {")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare a locals block");
    assert!(
        locals_block.contains("\"/-+/\""),
        "app_name derivation must collapse runs of hyphens to one via a regex like \
             /-+/: {locals_block}"
    );
    assert!(
        locals_block.matches("trim(").count() >= 2,
        "app_name derivation must trim leading/trailing hyphens both after collapsing \
             and after any length truncation: {locals_block}"
    );
}

#[test]
fn main_tf_app_name_safe_is_length_bounded() {
    // Container Apps names must be 2-32 characters: a 1-character package name is too short,
    // and past 24 characters "${app_name_safe}-migrate" exceeds 32.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let locals_block = content
        .split("locals {")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare a locals block");
    assert!(
        locals_block.contains("substr("),
        "app_name_safe must truncate to leave headroom for the longest suffix \
             (-migrate, 8 chars) appended to any Container Apps-family resource: \
             {locals_block}"
    );
    assert!(
        locals_block.contains("length(local.app_name_hyphenated) < 2"),
        "app_name_safe must pad a too-short base up to Azure's 2-character minimum: \
             {locals_block}"
    );
}

#[test]
fn main_tf_sanitized_locals_fall_back_when_input_sanitizes_to_nothing_or_a_digit() {
    // A package name like "_" sanitizes to an empty string, and a leading digit survives
    // sanitization. Key Vault, the Postgres server and others need a non-empty, letter-led
    // name, so both base locals fall back to a fixed alphabetic prefix in either case.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let locals_block = content
        .split("locals {")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare a locals block");

    assert!(
        locals_block.contains("app_name_alnum_raw == \"\" ? \"app\"")
            && locals_block.contains("app_name_hyphenated_raw == \"\" ? \"app\""),
        "both base locals must fall back to a non-empty alphabetic value when \
             sanitization leaves nothing: {locals_block}"
    );
    assert!(
        locals_block.matches("regex(\"^[a-z]\"").count() >= 2,
        "both base locals must check for (and fall back on) a non-letter-leading \
             sanitized value, not just an empty one: {locals_block}"
    );
}

#[test]
fn main_tf_app_name_alnum_is_length_bounded() {
    // ACR names are capped at 50 characters, and "acr" plus an 8-hex suffix take 11. Postgres
    // and Redis (63) derive from the same local, so bounding it once covers all three.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let locals_block = content
        .split("locals {")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("main.tf must declare a locals block");
    let alnum_line = locals_block
        .lines()
        .find(|l| l.trim_start().starts_with("app_name_alnum ="))
        .expect("locals must declare app_name_alnum");
    assert!(
        alnum_line.contains("substr("),
        "app_name_alnum must be length-bounded so ACR's 50-character limit (after \
             the fixed \"acr\" + 8-hex-char suffix) can never be exceeded: {alnum_line}"
    );
}

#[test]
fn main_tf_resource_group_and_identity_use_bounded_name() {
    // Resource groups (90 chars) and identities (128) are looser, but a package name is
    // unbounded: past 87 characters, "-rg" overflows. Both use the length-safe
    // `local.app_name_safe`.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();

    for resource in [
        "azurerm_resource_group\" \"this",
        "azurerm_user_assigned_identity\" \"this",
    ] {
        let block = content
            .split(&format!("resource \"{resource}\""))
            .nth(1)
            .unwrap_or_else(|| panic!("main.tf must declare resource \"{resource}\": {content}"));
        let name_line = block
            .lines()
            .find(|l| l.trim_start().starts_with("name"))
            .unwrap_or_else(|| panic!("{resource} must set a name: {block}"));
        assert!(
            name_line.contains("local.app_name_safe"),
            "{resource} must use the length-bounded local.app_name_safe, not raw \
                 var.app_name (unbounded — a long Cargo package name would overflow \
                 this resource's own name-length limit): {name_line}"
        );
    }
}

#[test]
fn main_tf_uses_bootstrap_image_and_ignores_later_image_drift() {
    // A new ACR has no image for the first revision, so the app and job start on a public
    // placeholder and ignore later image changes: `terraform apply` must not revert a cutover.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("image  = var.bootstrap_image")
            || content.contains("image = var.bootstrap_image"),
        "main.tf must set the container image to var.bootstrap_image: {content}"
    );
    // The app's list also carries `ingress[0].external_enabled` (#2312),
    // so match the image entry rather than a one-element list.
    assert_eq!(
        content.matches("template[0].container[0].image").count(),
        2,
        "both the app and the migration job must ignore image drift after bootstrap: {content}"
    );
    assert!(
        !content.contains("${var.image_tag}"),
        "main.tf must not build the Terraform-managed image from var.image_tag — \
             CI manages the real image out-of-band after bootstrap: {content}"
    );
}

#[test]
fn main_tf_has_migration_job() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("azurerm_container_app_job\" \"migrate\""),
        "main.tf must provision a one-shot migration Container Apps Job: {content}"
    );
    assert!(
        content.contains("manual_trigger_config"),
        "the migration job must only run when CI explicitly starts it: {content}"
    );
    assert!(
        content.contains("autumn migrate"),
        "the migration job must run `autumn migrate`: {content}"
    );
    assert!(
        content.contains("AUTUMN_DATABASE__PRIMARY_URL"),
        "the migration job must be wired to the same database secret as the app: {content}"
    );
}

#[test]
fn azure_cutover_wires_redis_url_when_the_job_has_it() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("azurerm_key_vault_secret\" \"redis_url\""),
        "main.tf must store the Redis connection string in Key Vault: {content}"
    );
    // The cutover sets the env vars (#2314). Without AUTUMN_CACHE__BACKEND=redis, Autumn keeps
    // its in-memory cache and never reads AUTUMN_CACHE__REDIS__URL.
    let script = fs::read_to_string(dir.join("azure-cutover.sh")).unwrap();
    assert!(
        script.contains(r#"{name: "AUTUMN_CACHE__BACKEND", value: "redis"}"#)
            && script.contains(r#"{name: "AUTUMN_CACHE__REDIS__URL", secretRef: "redis-url"}"#),
        "the cutover must select the Redis backend and wire its URL: {script}"
    );
    assert!(
        script.contains(
            r#"any(($job.properties.configuration.secrets // [])[]; .name == "redis-url")"#
        ),
        "the cutover must set the Redis env vars only when the job has redis-url: {script}"
    );
    assert!(
        !script.contains("AUTUMN_CACHE__REDIS_URL"),
        "the cutover must not use the single-underscore variant, which Autumn ignores: {script}"
    );
}

#[test]
fn main_tf_urlencodes_redis_access_key() {
    // Redis access keys may contain "/", which in a URL's userinfo would end the authority
    // early.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("urlencode(azurerm_redis_cache.this[0].primary_access_key)"),
        "the Redis access key must be urlencode()'d before being interpolated into \
             the rediss:// URL, the same way database_admin_password already is: {content}"
    );
}

#[test]
fn main_tf_documents_redis_cache_requires_app_level_plugin() {
    // Autumn's cache has no built-in Redis backend, so the app must also depend on
    // autumn-cache-redis and register RedisCachePlugin, or the env vars are never read.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        main_tf.contains("RedisCachePlugin"),
        "main.tf must document that the app needs RedisCachePlugin registered, not \
             just the env vars set: {main_tf}"
    );
    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    assert!(
        variables_tf.to_lowercase().contains("infrastructure only"),
        "variables.tf's enable_redis_cache description must warn this is \
             infrastructure-only: {variables_tf}"
    );
}

#[test]
fn main_tf_has_optional_redis_cache_gated_by_variable() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("azurerm_redis_cache"),
        "main.tf must optionally provision a Redis Cache: {content}"
    );
    assert!(
        content.contains("enable_redis_cache"),
        "the Redis Cache must be gated by an opt-in feature-flag variable: {content}"
    );
}

#[test]
fn main_tf_never_contains_secret_literals() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let lower = trimmed.to_lowercase();
        assert!(
            !lower.contains("password = \"") && !lower.contains("password=\""),
            "main.tf must never assign a literal secret value (only var./data. \
                 references are allowed): {trimmed}"
        );
    }
}

#[test]
fn main_tf_substitutes_project_name() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-blog");
    init(&dir, "my-blog", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        content.contains("my-blog"),
        "main.tf must substitute the project name: {content}"
    );
    assert!(
        !content.contains("{{"),
        "main.tf must not contain unsubstituted template placeholders: {content}"
    );
}

#[test]
fn variables_tf_declares_expected_inputs() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("variables.tf")).unwrap();
    for var in [
        "variable \"app_name\"",
        "variable \"location\"",
        "variable \"image_tag\"",
        "variable \"db_sku\"",
        "variable \"min_replicas\"",
        "variable \"max_replicas\"",
        "variable \"enable_redis_cache\"",
    ] {
        assert!(
            content.contains(var),
            "variables.tf must declare {var}: {content}"
        );
    }
    assert!(
        !content.contains("{{"),
        "variables.tf must not contain unsubstituted template placeholders: {content}"
    );
}

#[test]
fn azure_container_apps_defaults_to_zero_replicas_for_bootstrap_safety() {
    // The first revision runs a public placeholder only because Container Apps needs an image
    // before the ACR has one. Scale it to zero so it never starts with secrets or the identity.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();

    let variables_tf = fs::read_to_string(dir.join("variables.tf")).unwrap();
    let min_replicas_block = variables_tf
        .split("variable \"min_replicas\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("variables.tf must declare min_replicas");
    assert!(
        min_replicas_block.contains("default     = 0")
            || min_replicas_block.contains("default = 0"),
        "min_replicas must default to 0 so the public bootstrap image is not run \
             with production secrets before the first real deploy: {variables_tf}"
    );

    let tfvars = fs::read_to_string(dir.join("terraform.tfvars.example")).unwrap();
    assert!(
        tfvars.contains("min_replicas        = 0") || tfvars.contains("min_replicas = 0"),
        "terraform.tfvars.example must preserve the safe bootstrap default: {tfvars}"
    );
}

#[test]
fn azure_bootstrap_keeps_external_ingress_disabled_until_first_deploy() {
    // Between `terraform apply` and the first real-image cutover, no
    // inbound request may start the bootstrap placeholder revision.
    // `min_replicas = 0` does not stop the HTTP scale rule from waking
    // it, so external ingress stays disabled until the cutover (#2312).
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();

    let content = fs::read_to_string(dir.join("main.tf")).unwrap();
    let ingress_block = content
        .split("ingress {")
        .nth(1)
        .and_then(|rest| rest.split("\n  }").next())
        .expect("main.tf must declare the app ingress block");
    assert!(
        ingress_block.contains("external_enabled = false"),
        "external ingress must stay disabled until the first real deploy: {ingress_block}"
    );
    assert!(
        content.contains("ingress[0].external_enabled,"),
        "the app's lifecycle must ignore external_enabled, or a later \
             `terraform apply` closes the ingress the cutover opened"
    );
    assert!(
        !ingress_block.contains("external_enabled = true"),
        "external_enabled = true would let inbound traffic wake the bootstrap \
             placeholder with production secrets: {ingress_block}"
    );

    // The cutover script opens ingress after the real image is set.
    // azure_cutover_opens_ingress_only_after_the_real_revision_is_provisioned
    // pins the order.
    let script = fs::read_to_string(dir.join("azure-cutover.sh")).unwrap();
    assert!(
        script.contains("open_ingress"),
        "the cutover must enable external ingress: {script}"
    );
    // `ingress enable` builds a new ingress object, which drops custom
    // domains, IP restrictions and CORS.
    assert!(
        !script.contains("az containerapp ingress enable"),
        "the cutover must restore the saved ingress, not rebuild it: {script}"
    );
}

/// The `azurerm_container_app.this` block of a generated main.tf.
fn azure_app_block(main_tf: &str) -> &str {
    main_tf
        .split("resource \"azurerm_container_app\" \"this\"")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("main.tf must declare azurerm_container_app.this")
}

#[test]
fn azure_bootstrap_app_has_no_production_secrets_or_identity() {
    // #2314: the public bootstrap image must not get the secret refs or
    // the Key Vault-capable identity. Ingress and replica count are not
    // a guarantee.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    // A Windows checkout gives main.tf CRLF line endings.
    let content = fs::read_to_string(dir.join("main.tf"))
        .unwrap()
        .replace("\r\n", "\n");
    let app = azure_app_block(&content);
    for forbidden in [
        "identity {",
        "registry {",
        "secret {",
        "\"secret\"",
        "secret_name",
        "azurerm_user_assigned_identity",
        "azurerm_key_vault",
    ] {
        assert!(
            !app.contains(forbidden),
            "the bootstrap app must not contain `{forbidden}`: {app}"
        );
    }

    // The cutover attaches these outside Terraform. A later
    // `terraform apply` must not strip them from the live app.
    let lifecycle = app
        .split_once("ignore_changes = [")
        .and_then(|(_, rest)| rest.split_once("\n    ]"))
        .expect("the app must declare lifecycle.ignore_changes")
        .0;
    for ignored in [
        "identity",
        "registry",
        "secret",
        "template[0].container[0].env",
    ] {
        assert!(
            lifecycle.contains(ignored),
            "the app lifecycle must ignore `{ignored}`: {lifecycle}"
        );
    }
}

#[test]
fn azure_migrate_job_carries_the_full_app_secret_set() {
    // The cutover copies the job's secret refs to the app. A job with
    // only the database URL would deploy an app with no signing secret.
    // Versionless IDs let a Terraform secret rotation reach the app.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    // A Windows checkout gives main.tf CRLF line endings.
    let content = fs::read_to_string(dir.join("main.tf"))
        .unwrap()
        .replace("\r\n", "\n");
    let job = content
        .split_once("resource \"azurerm_container_app_job\" \"migrate\"")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .expect("main.tf must declare the migration job")
        .0;
    for secret in [
        "azurerm_key_vault_secret.database_url.versionless_id",
        "azurerm_key_vault_secret.signing_secret.versionless_id",
        "azurerm_key_vault_secret.redis_url[0].versionless_id",
    ] {
        assert!(
            job.contains(secret),
            "the migration job must reference {secret}: {job}"
        );
    }
    assert!(
        job.contains("manual_trigger_config"),
        "the job must run only when CI starts it: {job}"
    );
}

#[test]
fn azure_target_scaffolds_the_cutover_script() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    let files = init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    assert!(files.iter().any(|f| f == "azure-cutover.sh"));
    let script = fs::read_to_string(dir.join("azure-cutover.sh")).unwrap();
    assert!(script.starts_with("#!/usr/bin/env bash\n"));
    assert!(script.contains("set -euo pipefail"));
    assert!(
        !script.contains("{{"),
        "no template placeholder may reach the script: {script}"
    );
}
