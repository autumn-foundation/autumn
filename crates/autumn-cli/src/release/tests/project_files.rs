//! The `.dockerignore`, the signing-secret smoke gate, the production config and `--force`.

use super::*;

// ── .dockerignore content ─────────────────────────────────────────────────

#[test]
fn dockerignore_excludes_target() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".dockerignore")).unwrap();
    assert!(
        content.contains("target"),
        ".dockerignore must exclude target/"
    );
}

#[test]
fn dockerignore_excludes_git() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".dockerignore")).unwrap();
    assert!(content.contains(".git"), ".dockerignore must exclude .git");
}

#[test]
fn dockerignore_excludes_node_modules() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".dockerignore")).unwrap();
    assert!(
        content.contains("node_modules"),
        ".dockerignore must exclude node_modules"
    );
}

#[test]
fn dockerignore_excludes_dist() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".dockerignore")).unwrap();
    assert!(content.contains("dist"), ".dockerignore must exclude dist/");
}

#[test]
fn dockerignore_excludes_master_key() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".dockerignore")).unwrap();
    assert!(
        content.contains("/config/master.key") || content.contains("config/master.key"),
        ".dockerignore must exclude config/master.key"
    );
}

#[test]
fn dockerignore_excludes_terraform_state() {
    // The azure target scaffolds Terraform files next to the Dockerfile, so `docker build .`
    // after `terraform apply` would send the plaintext terraform.tfstate, with every secret,
    // into the build context.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let content = fs::read_to_string(dir.join(".dockerignore")).unwrap();
    for pattern in [".terraform/", "*.tfstate", "terraform.tfvars"] {
        assert!(
            content.contains(pattern),
            ".dockerignore must exclude {pattern:?} so terraform.tfstate is never sent \
                 to the Docker build context: {content}"
        );
    }
}

// ── signing-secret smoke gate ─────────────────────────────────────────────

#[test]
fn production_config_template_documents_signing_secret_env_var() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("autumn.production.toml.example")).unwrap();
    assert!(
        content.contains("AUTUMN_SECURITY__SIGNING_SECRET"),
        "production config template must document the signing-secret env var"
    );
}

#[test]
fn production_config_template_documents_openssl_rand_command() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("autumn.production.toml.example")).unwrap();
    assert!(
        content.contains("openssl rand -hex 32"),
        "production config template must show the secret generation command"
    );
}

#[test]
fn production_config_template_mentions_signing_secrets_guide() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("autumn.production.toml.example")).unwrap();
    assert!(
        content.contains("signing-secrets.md"),
        "production config template must link to the signing-secrets guide"
    );
}

#[test]
fn smoke_gate_passes_for_valid_config() {
    let content = r#"
# This is a comment with secret = "ignored"
[server]
port = 3000
"#;
    assert!(check_production_config_signing_secret(content).is_ok());
}

#[test]
fn smoke_gate_fails_when_secret_literal_committed() {
    let content = r#"
[security.signing_secret]
secret = "my-actual-secret-value-here"
"#;
    let err = check_production_config_signing_secret(content).unwrap_err();
    assert!(err.contains("committed signing secret literal"));
}

#[test]
fn smoke_gate_ignores_commented_secret_lines() {
    // Comments are allowed to mention the key name for documentation.
    let content = r#"
# secret = "example-value-for-docs"
# Set AUTUMN_SECURITY__SIGNING_SECRET instead
"#;
    assert!(check_production_config_signing_secret(content).is_ok());
}

#[test]
fn smoke_gate_passes_for_empty_previous_secrets() {
    let content = "
[security.signing_secret]
previous_secrets = []
";
    assert!(check_production_config_signing_secret(content).is_ok());
}

// ── production config content ─────────────────────────────────────────────

#[test]
fn production_config_has_placeholder_db_url_not_real_credentials() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("autumn.production.toml.example")).unwrap();
    assert!(
        content.contains("DATABASE_URL") || content.contains("url"),
        "production config must document the database URL setting"
    );
    // No uncommented line may mention a secret.
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        assert!(
            !trimmed.to_lowercase().contains("secret"),
            "production config must not contain real secrets"
        );
    }
}

#[test]
fn production_config_has_placeholder_for_project_name() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-blog");
    init(&dir, "my-blog", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("autumn.production.toml.example")).unwrap();
    assert!(
        content.contains("my-blog"),
        "production config must substitute project name"
    );
    assert!(
        !content.contains("{{project_name}}"),
        "production config must not contain unsubstituted placeholders"
    );
}

#[test]
fn production_config_documents_port() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("autumn.production.toml.example")).unwrap();
    assert!(
        content.contains("port"),
        "production config must document the port setting"
    );
}

// ── --force flag ──────────────────────────────────────────────────────────

#[test]
fn init_without_force_errors_if_dockerfile_exists() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join("Dockerfile"), "existing content").unwrap();
    let err = init(&dir, "my-app", false, Target::Default, InWeb).unwrap_err();
    assert!(
        matches!(err, ReleaseError::FileExists(_)),
        "expected FileExists, got: {err}"
    );
    assert!(
        err.to_string().contains("Dockerfile"),
        "error message must name the conflicting file"
    );
}

#[test]
fn init_without_force_errors_if_any_file_exists() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join(".dockerignore"), "existing").unwrap();
    let err = init(&dir, "my-app", false, Target::Default, InWeb).unwrap_err();
    assert!(matches!(err, ReleaseError::FileExists(_)));
}

#[test]
fn init_with_force_overwrites_existing_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    fs::write(dir.join("Dockerfile"), "old content").unwrap();
    init(&dir, "my-app", true, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert_ne!(
        content, "old content",
        "Dockerfile must be overwritten with --force"
    );
}
