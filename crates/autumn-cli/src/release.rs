//! Production deployment scaffolding for `autumn release init`.
//!
//! Emits a curated set of files (Dockerfile, .dockerignore, config example,
//! and optional target-specific scaffolds) at the project root.

// This module still calls `process::exit`. Return errors to `main` instead,
// then remove this line.
#![allow(clippy::exit)]

use crate::git_root::find_git_root;
use std::fs;
use std::path::Path;

pub mod templates {
    pub const DOCKERFILE: &str = include_str!("templates/release/Dockerfile.tmpl");
    pub const DOCKERIGNORE: &str = include_str!("templates/release/.dockerignore.tmpl");
    pub const PRODUCTION_CONFIG: &str =
        include_str!("templates/release/autumn.production.toml.example.tmpl");
    pub const FLY_TOML: &str = include_str!("templates/release/fly.toml.tmpl");
    pub const DOCKER_COMPOSE: &str = include_str!("templates/release/docker-compose.yml.tmpl");
    pub const AZURE_MAIN_TF: &str = include_str!("templates/release/main.tf.tmpl");
    pub const AZURE_VARIABLES_TF: &str = include_str!("templates/release/variables.tf.tmpl");
    pub const AZURE_OUTPUTS_TF: &str = include_str!("templates/release/outputs.tf.tmpl");
    pub const AZURE_TFVARS_EXAMPLE: &str =
        include_str!("templates/release/terraform.tfvars.example.tmpl");
    pub const AZURE_DEPLOY_WORKFLOW: &str = include_str!("templates/release/azure-deploy.yml.tmpl");
    pub const AZURE_CUTOVER_SCRIPT: &str = include_str!("templates/release/azure-cutover.sh.tmpl");

    pub const AWS_APP_RUNNER_MAIN_TF: &str =
        include_str!("templates/release/aws-app-runner-main.tf.tmpl");
    pub const AWS_APP_RUNNER_VARIABLES_TF: &str =
        include_str!("templates/release/aws-app-runner-variables.tf.tmpl");
    pub const AWS_APP_RUNNER_OUTPUTS_TF: &str =
        include_str!("templates/release/aws-app-runner-outputs.tf.tmpl");
    pub const AWS_APP_RUNNER_TFVARS_EXAMPLE: &str =
        include_str!("templates/release/aws-app-runner-terraform.tfvars.example.tmpl");

    pub const AWS_ECS_MAIN_TF: &str = include_str!("templates/release/aws-ecs-main.tf.tmpl");
    pub const AWS_ECS_VARIABLES_TF: &str =
        include_str!("templates/release/aws-ecs-variables.tf.tmpl");
    pub const AWS_ECS_OUTPUTS_TF: &str = include_str!("templates/release/aws-ecs-outputs.tf.tmpl");
    pub const AWS_ECS_TFVARS_EXAMPLE: &str =
        include_str!("templates/release/aws-ecs-terraform.tfvars.example.tmpl");
    pub const AWS_DEPLOY_WORKFLOW: &str = include_str!("templates/release/aws-deploy.yml.tmpl");

    pub const GCP_CLOUD_RUN_MAIN_TF: &str =
        include_str!("templates/release/gcp-cloud-run-main.tf.tmpl");
    pub const GCP_CLOUD_RUN_VARIABLES_TF: &str =
        include_str!("templates/release/gcp-cloud-run-variables.tf.tmpl");
    pub const GCP_CLOUD_RUN_OUTPUTS_TF: &str =
        include_str!("templates/release/gcp-cloud-run-outputs.tf.tmpl");
    pub const GCP_CLOUD_RUN_TFVARS_EXAMPLE: &str =
        include_str!("templates/release/gcp-cloud-run-terraform.tfvars.example.tmpl");
    pub const GCP_DEPLOY_WORKFLOW: &str = include_str!("templates/release/gcp-deploy.yml.tmpl");

    // Kubernetes: a Helm chart and a Kustomize base (issue #3069).
    pub const HELM_CHART: &str = include_str!("templates/release/kubernetes/helm/Chart.yaml.tmpl");
    pub const HELM_VALUES: &str =
        include_str!("templates/release/kubernetes/helm/values.yaml.tmpl");
    pub const HELM_IGNORE: &str =
        include_str!("templates/release/kubernetes/helm/.helmignore.tmpl");
    pub const HELM_HELPERS: &str =
        include_str!("templates/release/kubernetes/helm/templates/_helpers.tpl.tmpl");
    pub const HELM_DEPLOYMENT: &str =
        include_str!("templates/release/kubernetes/helm/templates/deployment.yaml.tmpl");
    pub const HELM_ROLLOUT: &str =
        include_str!("templates/release/kubernetes/helm/templates/rollout.yaml.tmpl");
    pub const HELM_CANARY: &str =
        include_str!("templates/release/kubernetes/helm/templates/canary.yaml.tmpl");
    pub const HELM_SERVICE: &str =
        include_str!("templates/release/kubernetes/helm/templates/service.yaml.tmpl");
    pub const HELM_INGRESS: &str =
        include_str!("templates/release/kubernetes/helm/templates/ingress.yaml.tmpl");
    pub const HELM_HPA: &str =
        include_str!("templates/release/kubernetes/helm/templates/hpa.yaml.tmpl");
    pub const HELM_PDB: &str =
        include_str!("templates/release/kubernetes/helm/templates/pdb.yaml.tmpl");
    pub const HELM_POD_MONITOR: &str =
        include_str!("templates/release/kubernetes/helm/templates/podmonitor.yaml.tmpl");
    pub const HELM_NOTES: &str =
        include_str!("templates/release/kubernetes/helm/templates/NOTES.txt.tmpl");
    pub const KUSTOMIZATION: &str =
        include_str!("templates/release/kubernetes/kustomize/kustomization.yaml.tmpl");
    pub const KUSTOMIZE_DEPLOYMENT: &str =
        include_str!("templates/release/kubernetes/kustomize/deployment.yaml.tmpl");
    pub const KUSTOMIZE_SERVICE: &str =
        include_str!("templates/release/kubernetes/kustomize/service.yaml.tmpl");
    pub const KUSTOMIZE_PDB: &str =
        include_str!("templates/release/kubernetes/kustomize/pdb.yaml.tmpl");
    pub const KUSTOMIZE_INGRESS: &str =
        include_str!("templates/release/kubernetes/kustomize/ingress.yaml.tmpl");
    pub const KUSTOMIZE_COMPONENT: &str =
        include_str!("templates/release/kubernetes/kustomize/component.yaml.tmpl");
}

/// First `autumn-cli` release that ships the issue #1615 supply-chain surface:
/// the `autumn sbom` subcommand AND `autumn build --auditable`.
///
/// The generated Dockerfile `cargo install`s the CLI at
/// `{{autumn_cli_version}}` — which renders THIS CLI's own version. Between a
/// feature merging and the next release that is an ALREADY-PUBLISHED version
/// predating the feature, so a scaffold generated from a source build in that
/// window would invoke `autumn sbom` (no such subcommand) or `autumn build
/// --auditable` (no such flag) and the image would not build at all.
///
/// `0.7.1` means "any release after 0.7.0", which is every future version, so
/// this needs no maintenance when the next version number is chosen: the gated
/// steps switch themselves on the moment a CLI that can satisfy them is what
/// gets installed. Until then the scaffold still produces a working image —
/// with the verified Tailwind download and, on the default (non-embed) path,
/// an auditable binary, since `cargo auditable build` needs only the
/// cargo-auditable crate and nothing from the autumn CLI.
const SUPPLY_CHAIN_MIN_CLI_VERSION: &str = "0.7.1";

/// Builder-stage step that writes the image's `CycloneDX` inventory.
///
/// A raw literal on purpose: these lines land verbatim in a generated
/// Dockerfile, so any escaping cleverness here shows up as stray indentation
/// in every scaffolded project.
const SBOM_GENERATE_STEP: &str = r#"
# Machine-readable inventory of everything compiled into this image, generated
# from the very source tree that produced the binary above, resolving the same
# features that build used and filtered to this builder's own target triple.
# Without that filter the document lists target-specific dependencies for every
# platform — the whole `windows-*` family — none of which can be in a Linux
# image. Deliberately no `--locked`: a project whose Cargo.lock has drifted
# still builds (its own build would have updated the lock anyway), and the SBOM
# records what was actually resolved. Add `--locked` for the stricter posture.
RUN autumn sbom{{sbom_features}} \
    --filter-platform "$(rustc -vV | grep '^host:' | cut -d' ' -f2)" \
    --output /app/sbom.cdx.json
"#;

/// Runtime-stage copy that carries the inventory into the shipped image.
const SBOM_RUNTIME_COPY: &str = r"# Supply-chain inventory, at a fixed path so scanners and `docker cp` can find
# it without knowing anything about autumn. The binary itself independently
# carries the same list (see cargo-auditable above); docs/guide/supply-chain.md
# shows how to cross-check the two.
COPY --chown=autumn:autumn --from=builder /app/sbom.cdx.json /usr/share/autumn/sbom.cdx.json
";

/// Continuation of the runtime image's `LABEL` instruction, pointing a scanner
/// at the in-image SBOM without any autumn-specific knowledge.
const SBOM_LABELS: &str = concat!(
    " \\\n      io.autumn.sbom.format=\"CycloneDX\"",
    " \\\n      io.autumn.sbom.path=\"/usr/share/autumn/sbom.cdx.json\""
);

/// Keep or delete a `{{sbom_steps_begin}}` … `{{sbom_steps_end}}` region.
///
/// The generated deploy workflows extract and attest the SBOM baked into the
/// image, which only exists when the pinned CLI could generate it (see
/// [`SUPPLY_CHAIN_MIN_CLI_VERSION`]). Rather than duplicate each cloud's image
/// expression and env block in Rust, the steps live in the template between
/// markers and this either unwraps them or removes them wholesale.
fn strip_sbom_block(rendered: &str, keep: bool) -> String {
    // Most templates carry no markers; return them untouched so their trailing newline is
    // not normalised.
    if !rendered.contains("{{sbom_steps_begin}}") {
        return rendered.to_owned();
    }
    let mut out = String::with_capacity(rendered.len());
    let mut inside = false;
    for line in rendered.lines() {
        let trimmed = line.trim();
        if trimmed == "{{sbom_steps_begin}}" {
            inside = true;
            continue;
        }
        if trimmed == "{{sbom_steps_end}}" {
            inside = false;
            continue;
        }
        if inside && !keep {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Parse `x.y.z` (ignoring any `-pre`/`+build` suffix) for ordering.
fn semver_triple(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['-', '+']).next().filter(|s| !s.is_empty())?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether a Dockerfile pinned to `cli_version` can run this release's
/// supply-chain CLI surface.
///
/// An unparseable version is treated as capable: it is not a published
/// crates.io release, so it is a local/source build, which by definition has
/// whatever this CLI has.
fn cli_supports_supply_chain_flags(cli_version: &str) -> bool {
    match (
        semver_triple(cli_version),
        semver_triple(SUPPLY_CHAIN_MIN_CLI_VERSION),
    ) {
        (Some(have), Some(need)) => have >= need,
        _ => true,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    #[error("'{0}' already exists — run with --force to overwrite")]
    FileExists(String),

    #[error("failed to read Cargo.toml: {0}")]
    CargoToml(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Roles(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Default,
    Fly,
    DockerCompose,
    AzureContainerApps,
    AwsAppRunner,
    AwsEcs,
    GcpCloudRun,
    Kubernetes,
}

impl std::str::FromStr for Target {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "fly" => Ok(Self::Fly),
            "docker-compose" => Ok(Self::DockerCompose),
            "azure-container-apps" => Ok(Self::AzureContainerApps),
            "aws-app-runner" => Ok(Self::AwsAppRunner),
            "aws-ecs" => Ok(Self::AwsEcs),
            "gcp-cloud-run" => Ok(Self::GcpCloudRun),
            "kubernetes" => Ok(Self::Kubernetes),
            other => Err(format!(
                "unknown target '{other}'; expected 'fly', 'docker-compose', \
                 'azure-container-apps', 'aws-app-runner', 'aws-ecs', 'gcp-cloud-run', \
                 or 'kubernetes'"
            )),
        }
    }
}

/// Whether `target` scaffolds a Terraform-based deployment (as opposed to
/// `fly`/`docker-compose`'s plain config files). Terraform targets share two
/// behaviors: a merged `.gitignore` (state files hold every secret in
/// plaintext) and, when their workflow lands under a nested Cargo workspace
/// member, the same GitHub Actions discoverability warning.
const fn is_terraform_target(target: Target) -> bool {
    matches!(
        target,
        Target::AzureContainerApps | Target::AwsAppRunner | Target::AwsEcs | Target::GcpCloudRun
    )
}

#[derive(Clone)]
pub enum ReleaseAction {
    Init {
        force: bool,
        target: Target,
        /// Scaffold a separate `worker` service (docker-compose target) that runs
        /// the app's worker role alongside a web-only `app` service. For the
        /// kubernetes and fly targets: a `web` and a `worker` workload.
        split_workers: bool,
        /// The roles that get a workload (`--roles`). Empty: see
        /// [`crate::release_roles::manifest_roles`].
        roles: Vec<String>,
    },
}

/// Where the app's worker role runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workers {
    /// The one app service runs every role.
    InWeb,
    /// `--split-workers`: a `worker` service or workload apart from `web`.
    Split,
}

impl Workers {
    /// From the `--split-workers` flag.
    #[must_use]
    pub const fn from_flag(split_workers: bool) -> Self {
        if split_workers {
            Self::Split
        } else {
            Self::InWeb
        }
    }
}

pub fn run(action: ReleaseAction) {
    eprintln!("🍂 autumn release\n");

    let cwd = std::env::current_dir().unwrap_or_else(|e| {
        eprintln!("Error: cannot determine current directory: {e}");
        std::process::exit(1);
    });

    match action {
        ReleaseAction::Init {
            force,
            target,
            split_workers,
            roles,
        } => {
            let project_name = read_project_name(&cwd).unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                std::process::exit(1);
            });

            match init_with_roles(
                &cwd,
                &project_name,
                force,
                target,
                Workers::from_flag(split_workers),
                &roles,
            ) {
                Ok(files) => {
                    for f in &files {
                        println!("  Created {f}");
                    }

                    let workflow_file = planned_files(target)
                        .into_iter()
                        .map(|(name, _)| name)
                        .find(|name| name.starts_with(".github/workflows/"));
                    if let Some(workflow_file) = workflow_file
                        && let Some(warning) =
                            nested_workflow_relocation_warning(&cwd, workflow_file)
                    {
                        eprintln!("\n{warning}");
                    }

                    let config_path = cwd.join("autumn.production.toml.example");
                    if let Ok(content) = std::fs::read_to_string(&config_path)
                        && let Err(e) = check_production_config_signing_secret(&content)
                    {
                        eprintln!("Warning: smoke gate failed for generated config: {e}");
                    }

                    println!();
                    println!("Next steps:");
                    println!(
                        "  1. Generate and set your signing secret (REQUIRED before production boot):"
                    );
                    println!(
                        "       export AUTUMN_SECURITY__SIGNING_SECRET=\"$(openssl rand -hex 32)\""
                    );
                    println!("     Smoke-gate check — the app must refuse to start without it:");
                    println!("       AUTUMN_ENV=prod docker run --rm \\");
                    println!("         -e AUTUMN_DATABASE__PRIMARY_URL=... \\");
                    println!("         {project_name} 2>&1 | grep -i 'signing secret'");
                    println!("     And must start with it:");
                    println!("       AUTUMN_ENV=prod docker run --rm \\");
                    println!("         -e AUTUMN_DATABASE__PRIMARY_URL=... \\");
                    println!(
                        "         -e AUTUMN_SECURITY__SIGNING_SECRET=\"$AUTUMN_SECURITY__SIGNING_SECRET\" \\"
                    );
                    println!("         {project_name}");
                    println!();
                    println!("  2. Build, migrate the primary once, then run web replicas:");
                    println!("       docker build -t {project_name} .");
                    println!("       AUTUMN_DATABASE__PRIMARY_URL=... autumn migrate");
                    println!(
                        "       docker run --rm -p 3000:3000 -e AUTUMN_DATABASE__PRIMARY_URL=... \\"
                    );
                    println!(
                        "         -e AUTUMN_SECURITY__SIGNING_SECRET=\"$AUTUMN_SECURITY__SIGNING_SECRET\" \\"
                    );
                    println!("         {project_name}");
                    println!();
                    println!(
                        "  See docs/guide/deployment.md and docs/guide/signing-secrets.md for the full walkthrough."
                    );
                    if target == Target::Kubernetes {
                        println!("{}", kubernetes_next_steps(&project_name));
                    }
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        }
    }
}

/// Validate a generated production config file for signing-secret compliance.
///
/// Returns `Ok(())` when the config file correctly documents the signing
/// secret via an environment variable reference (not a committed literal value).
/// Returns `Err` with a human-readable explanation when the file contains a
/// committed secret literal.
///
/// Used by the release checklist smoke gate to verify that generated
/// deployment files obey the "never commit secrets" rule.
///
/// # Errors
///
/// Returns a string error message when a raw signing secret literal is found
/// in a non-comment line of `content`.
pub fn check_production_config_signing_secret(content: &str) -> Result<(), String> {
    for (line_num, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        // A `secret = <non-empty>` line outside a comment is a committed secret literal.
        if let Some(rest) = trimmed.strip_prefix("secret") {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let value = rest.trim().trim_matches('"').trim_matches('\'');
                if !value.is_empty() && value != "[]" {
                    return Err(format!(
                        "line {}: production config contains a committed signing secret literal \
                         at `secret = ...`; use AUTUMN_SECURITY__SIGNING_SECRET env var instead",
                        line_num + 1,
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn read_project_name(dir: &Path) -> Result<String, ReleaseError> {
    let path = dir.join("Cargo.toml");
    let content = fs::read_to_string(&path)
        .map_err(|e| ReleaseError::CargoToml(format!("{}: {e}", path.display())))?;

    // Check for workspace root before parsing; workspace-only Cargo.toml files
    // may not parse cleanly as a member manifest.
    if content.contains("[workspace]") && !content.contains("[package]") {
        return Err(ReleaseError::CargoToml(
            "found [workspace] but no [package] — run this command from a member crate directory, not the workspace root".into(),
        ));
    }

    let parsed: toml::Value = toml::from_str(&content)
        .map_err(|e| ReleaseError::CargoToml(format!("parse error: {e}")))?;
    parsed
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_owned)
        .ok_or_else(|| ReleaseError::CargoToml("missing [package] name".into()))
}

/// For targets that scaffold a nested workflow file (currently
/// `.github/workflows/azure-deploy.yml` and `.github/workflows/aws-deploy.yml`),
/// `workflow_rel_path` is written under `dir` — but GitHub Actions only
/// discovers workflow files under the git repository ROOT's
/// `.github/workflows/`, never an arbitrary subdirectory's (see
/// <https://docs.github.com/en/actions/concepts/workflows-and-actions/workflows>).
/// `autumn release init` explicitly supports running from a Cargo workspace
/// member directory (`read_project_name` rejects only the workspace root
/// itself), so a scaffold run from `examples/blog/` writes a workflow that
/// would silently never fire. Returns an actionable warning to print in
/// that case; `None` when `dir` IS the git root (the common, correct case)
/// or isn't inside a git repository at all (nothing more specific to say).
fn nested_workflow_relocation_warning(dir: &Path, workflow_rel_path: &str) -> Option<String> {
    let git_root = find_git_root(dir)?;
    if git_root == dir {
        return None;
    }
    let rel = dir.strip_prefix(&git_root).ok()?;
    // The `working-directory:` runs on a Linux CI runner whatever OS ran `autumn release init`,
    // so join with `/`: `rel.display()` uses `\` on Windows.
    let rel_forward_slash = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    Some(format!(
        "Warning: this project lives inside a Git repository whose root is\n\
         {}, but `{workflow_rel_path}` was written under\n\
         {} — GitHub Actions only discovers workflow files under the\n\
         repository ROOT's `.github/workflows/`, so this workflow will never\n\
         run as-is. Move it to {}/{workflow_rel_path} and add\n\
         the following so its `docker build` step still finds this crate's\n\
         Dockerfile:\n\
         \n\
         defaults:\n  run:\n    working-directory: {rel_forward_slash}\n\
         \n\
         `hashFiles` and `subject-path` ignore `working-directory`. Also change\n\
         `POSTURE_MANIFEST` in the top-level `env:` block. Set it to the manifest\n\
         path from the repository root. If you do not, the posture attestation\n\
         is skipped:\n\
         \n\
         POSTURE_MANIFEST: {rel_forward_slash}/security-posture.json\n",
        git_root.display(),
        dir.display(),
        git_root.display(),
    ))
}

/// Emit release scaffolding files into `dir` for the given `project_name`.
///
/// Returns the list of file names written. Returns [`ReleaseError::FileExists`]
/// if any output file already exists and `force` is `false`.
#[cfg(test)]
pub fn init(
    dir: &Path,
    project_name: &str,
    force: bool,
    target: Target,
    workers: Workers,
) -> Result<Vec<String>, ReleaseError> {
    init_with_roles(dir, project_name, force, target, workers, &[])
}

/// Write the release files for `target`, with an explicit role list (`--roles`).
///
/// # Errors
///
/// [`ReleaseError::FileExists`] when a file exists and `force` is `false`,
/// [`ReleaseError::Roles`] when the role set is not valid, and I/O errors.
pub fn init_with_roles(
    dir: &Path,
    project_name: &str,
    force: bool,
    target: Target,
    workers: Workers,
    roles: &[String],
) -> Result<Vec<String>, ReleaseError> {
    let files = plan_output(dir, project_name, target, workers, roles)?;

    if !force {
        for (name, _) in &files {
            if dir.join(name).exists() {
                return Err(ReleaseError::FileExists(name.clone()));
            }
        }
    }

    // Merge .gitignore before writing any scaffold file: it can fail (e.g. invalid UTF-8), and
    // failing afterwards would leave a partial scaffold that blocks a retry without --force.
    if is_terraform_target(target) {
        ensure_terraform_gitignore_entries(dir)?;
    }

    let mut created = Vec::new();
    for (name, content) in files {
        let path = dir.join(&name);
        // Some targets nest files under a subdirectory (e.g. `.github/workflows/`).
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, content)?;
        created.push(name);
    }

    Ok(created)
}

/// Every file `init` writes for `target`, as `(path, content)`. Writes
/// nothing.
///
/// # Errors
///
/// [`ReleaseError::Roles`] when the role set is not valid.
pub fn plan_output(
    dir: &Path,
    project_name: &str,
    target: Target,
    workers: Workers,
    roles: &[String],
) -> Result<Vec<(String, String)>, ReleaseError> {
    // Embed assets only when the project defines the `embed-assets` feature. Older apps keep the
    // disk-based build (`cargo build --release` plus `COPY static`).
    let embed = project_has_embed_assets(dir);
    if !roles.is_empty() && !matches!(target, Target::Kubernetes | Target::Fly) {
        return Err(ReleaseError::Roles(
            "--roles works only with --target kubernetes or --target fly".to_owned(),
        ));
    }
    let role_set = if matches!(target, Target::Kubernetes | Target::Fly) {
        let presets = crate::release_roles::read_presets(dir).map_err(ReleaseError::Roles)?;
        crate::release_roles::manifest_roles(&presets, roles, workers == Workers::Split)
            .map_err(ReleaseError::Roles)?
    } else {
        Vec::new()
    };

    let runtime_roles = if role_set.is_empty() {
        String::new()
    } else {
        crate::release_roles::runtime_role_config(dir, &role_set).map_err(ReleaseError::Roles)?
    };
    let mut files: Vec<(String, String)> = planned_files(target)
        .into_iter()
        .map(|(name, template)| {
            let content = render(template, project_name, embed, workers);
            let mut content =
                crate::release_roles::fill_role_blocks(&content, &role_set, project_name);
            // The image runs with this file as its autumn.toml.
            if name == "autumn.production.toml.example" {
                content.push_str(&runtime_roles);
            }
            (name.to_owned(), content)
        })
        .collect();
    if target == Target::Fly && !role_set.iter().any(|role| role.serves_http) {
        return Err(ReleaseError::Roles(
            "the fly target needs at least one role that serves HTTP".to_owned(),
        ));
    }
    if target == Target::Kubernetes {
        for (name, template) in
            crate::release_roles::kustomize_files(&role_set, &k8s_name(project_name))
        {
            files.push((name, render(&template, project_name, embed, workers)));
        }
    }
    Ok(files)
}

/// Terraform state (`*.tfstate*`) holds every secret value in plaintext —
/// `sensitive = true` on a variable only redacts CLI plan/apply output, never
/// the state file — and a real `terraform.tfvars` holds the operator's own
/// secret values. None of that may ever land in version control. Shared by
/// every Terraform-based target (`azure-container-apps`, `aws-app-runner`,
/// `aws-ecs`) — the comment names all three so it stays legible however the
/// project got its `.gitignore` merged.
const TERRAFORM_GITIGNORE_ENTRIES: &[&str] = &[
    "# Terraform (autumn release init --target azure-container-apps / aws-app-runner / aws-ecs / gcp-cloud-run)",
    ".terraform/",
    "*.tfstate",
    "*.tfstate.*",
    "terraform.tfvars",
];

/// Whether `pattern` is still in effect by the end of `existing`, applying
/// git's own "last matching rule wins" semantics. Deliberately conservative
/// rather than a full gitignore glob engine (`*`, `**`, `?`, character
/// classes, directory-anchoring rules): once `pattern` has appeared, ANY
/// later negation line — not just an exact `!pattern` match — is treated
/// as potentially un-ignoring it again, since a broader wildcard like
/// `!*.tfvars` or a blanket `!*` also defeats it and being unable to prove
/// a negation doesn't apply must never be mistaken for proof that it
/// doesn't. The cost of this conservatism is, at worst, an unrelated
/// negation elsewhere in the file causing a harmless re-append (a
/// duplicate line) on the next run — never a false "already protected".
fn gitignore_pattern_still_effective(existing: &str, pattern: &str) -> bool {
    let mut effective = false;
    for line in existing.lines() {
        let line = line.trim();
        if line == pattern {
            effective = true;
        } else if effective && line.starts_with('!') {
            effective = false;
        }
    }
    effective
}

/// Ensure `dir/.gitignore` excludes Terraform state and the operator's real
/// `terraform.tfvars`, merging into an existing file (creating one if
/// missing) without touching unrelated lines. Idempotent: a re-run (e.g.
/// under `--force`) never duplicates entries whose protection still holds —
/// but does re-append one whose earlier occurrence has since been negated,
/// since re-asserting it after the negation is the only way to make it the
/// final (and therefore effective) matching rule again.
fn ensure_terraform_gitignore_entries(dir: &Path) -> std::io::Result<()> {
    let path = dir.join(".gitignore");
    // Only a missing file defaults to empty. Any other read error must propagate, or the write
    // below would replace the operator's real content with just the Terraform entries.
    let existing = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let missing: Vec<&str> = TERRAFORM_GITIGNORE_ENTRIES
        .iter()
        .copied()
        .filter(|line| {
            if line.starts_with('#') {
                !existing.lines().any(|l| l.trim() == *line)
            } else {
                !gitignore_pattern_still_effective(&existing, line)
            }
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }

    let mut updated = existing;
    if !updated.is_empty() {
        if !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push('\n');
    }
    for line in missing {
        updated.push_str(line);
        updated.push('\n');
    }
    fs::write(path, updated)
}

// ── helpers ───────────────────────────────────────────────────────────────────

/// Whether the project at `dir` defines an `embed-assets` Cargo feature, i.e.
/// it is wired for single-binary embedded builds (`autumn build --embed`).
///
/// Parses the `[features]` table rather than substring-matching the file, so a
/// comment or unrelated text mentioning "embed-assets" doesn't cause
/// `autumn build --embed` (which would then fail for a project that lacks the
/// feature) to be baked into the generated Dockerfile.
fn project_has_embed_assets(dir: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(dir.join("Cargo.toml")) else {
        return false;
    };
    let Ok(parsed) = toml::from_str::<toml::Table>(&contents) else {
        return false;
    };
    parsed
        .get("features")
        .and_then(toml::Value::as_table)
        .is_some_and(|features| features.contains_key("embed-assets"))
}

/// The extra `worker:` service block spliced into the docker-compose output when
/// `--split-workers` is set. Runs the SAME image (`build: .`) and default
/// entrypoint as the `app` service, but with `AUTUMN_ROLE=worker` so it runs the
/// job workers + scheduler only. Shares the app's database URL, signing secret,
/// and one-shot migration gate. Both tiers use the durable `postgres` jobs
/// backend so the queue is shared across the separate web and worker processes
/// (the in-process `local` backend can't span processes).
const WORKER_SERVICE_BLOCK: &str = "\n  worker:\n    build: .\n    environment:\n      \
AUTUMN_PROFILE: prod\n      AUTUMN_ROLE: worker\n      AUTUMN_JOBS__BACKEND: postgres\n      \
AUTUMN_DATABASE__PRIMARY_URL: postgres://autumn:autumn@db:5432/{{project_name}}_prod\n      \
AUTUMN_SECURITY__SIGNING_SECRET: \"${AUTUMN_SECURITY__SIGNING_SECRET:?set it first}\"\n    \
depends_on:\n      db:\n        condition: service_healthy\n      migrate:\n        \
condition: service_completed_successfully\n    restart: unless-stopped\n";

/// The web-tier role env spliced into the `app` service when `--split-workers`
/// is set: pin the app to the HTTP-only `web` role and the shared `postgres`
/// jobs backend so enqueues land in the queue the worker process drains.
const WEB_ROLE_ENV: &str = "\n      AUTUMN_ROLE: web\n      AUTUMN_JOBS__BACKEND: postgres";

fn render(template: &str, project_name: &str, embed: bool, workers: Workers) -> String {
    render_for_cli(
        template,
        project_name,
        embed,
        workers,
        env!("CARGO_PKG_VERSION"),
    )
}

/// The Dockerfile/deploy-workflow renderer, with the pinned CLI version
/// injectable so both sides of the [`cli_supports_supply_chain_flags`] gate are
/// testable.
fn render_for_cli(
    template: &str,
    project_name: &str,
    embed: bool,
    workers: Workers,
    cli_version: &str,
) -> String {
    // `--auditable` is an autumn CLI flag (unlike `cargo auditable build`, which needs only the
    // cargo-auditable crate), so an older pinned CLI rejects it. Gate it and its Dockerfile
    // comment on the CLI version.
    let (embed_auditable_note, embed_auditable) = if cli_supports_supply_chain_flags(cli_version) {
        (
            "# `--auditable` routes BOTH compile phases through `cargo auditable`, so the\n\
                 # shipped binary carries its own dependency list.\n",
            " --auditable",
        )
    } else {
        ("", "")
    };
    let embed_build_step = format!(
        "# Single-binary build: fingerprint static assets, then compile with the\n\
         # embed-assets feature so the binary serves static/ (incl. the fingerprint\n\
         # manifest) and i18n locales from itself — no sidecar directories. The app\n\
         # opts in via `.embedded_static()` / `.embedded_locales()` (see src/main.rs).\n\
         {embed_auditable_note}\
         RUN autumn build --embed{embed_auditable}"
    );
    let (build_step, static_copy) = if embed {
        (
            embed_build_step.as_str(),
            "# Assets and locales are embedded in the binary (`autumn build --embed`);\n\
             # only migrations/ is staged, for the one-shot `autumn migrate` job.\n",
        )
    } else {
        (
            "# `cargo auditable` embeds the resolved dependency list into the binary so it\n\
             # can report its own crate versions with no source tree — see\n\
             # docs/guide/supply-chain.md. Otherwise an ordinary release build.\n\
             RUN cargo auditable build --release",
            "COPY --chown=autumn:autumn --from=builder /app/static /app/static\n",
        )
    };
    // `autumn sbom` exists only from `SUPPLY_CHAIN_MIN_CLI_VERSION`. Against an older pin the
    // steps are omitted, so `docker build` still succeeds without an SBOM. The SBOM resolves the
    // binary's features: `embed-assets` pulls in optional dependencies the default set misses.
    let emits_sbom = cli_supports_supply_chain_flags(cli_version);
    let sbom_generate_step = if emits_sbom {
        SBOM_GENERATE_STEP.replace(
            "{{sbom_features}}",
            if embed {
                " --features embed-assets"
            } else {
                ""
            },
        )
    } else {
        String::new()
    };
    let (sbom_runtime_copy, sbom_labels) = if emits_sbom {
        (SBOM_RUNTIME_COPY, SBOM_LABELS)
    } else {
        ("", "")
    };
    // Split-topology placeholders exist only in the docker-compose template. Substitute them
    // before `{{project_name}}` so the worker block's own `{{project_name}}` tokens are replaced.
    let (worker_service, web_role_env) = if workers == Workers::Split {
        (WORKER_SERVICE_BLOCK, WEB_ROLE_ENV)
    } else {
        ("", "")
    };
    let rendered = template
        .replace("{{worker_service}}", worker_service)
        .replace("{{app_role_env}}", web_role_env)
        .replace("{{k8s_name}}", &k8s_name(project_name))
        .replace("{{project_name}}", project_name)
        .replace("{{rust_version}}", crate::MSRV)
        .replace("{{autumn_cli_version}}", cli_version)
        .replace("{{diesel_cli_version}}", "2.3.8")
        .replace("{{build_step}}", build_step)
        .replace("{{static_copy}}", static_copy)
        .replace("{{sbom_generate_step}}", &sbom_generate_step)
        .replace("{{sbom_runtime_copy}}", sbom_runtime_copy)
        .replace("{{sbom_labels}}", sbom_labels);
    strip_sbom_block(&rendered, cli_supports_supply_chain_flags(cli_version))
}

fn planned_files(target: Target) -> Vec<(&'static str, &'static str)> {
    let mut files: Vec<(&'static str, &'static str)> = vec![
        ("Dockerfile", templates::DOCKERFILE),
        (".dockerignore", templates::DOCKERIGNORE),
        (
            "autumn.production.toml.example",
            templates::PRODUCTION_CONFIG,
        ),
    ];
    match target {
        Target::Fly => files.push(("fly.toml", templates::FLY_TOML)),
        Target::DockerCompose => files.push(("docker-compose.yml", templates::DOCKER_COMPOSE)),
        Target::AzureContainerApps => {
            files.push(("main.tf", templates::AZURE_MAIN_TF));
            files.push(("variables.tf", templates::AZURE_VARIABLES_TF));
            files.push(("outputs.tf", templates::AZURE_OUTPUTS_TF));
            files.push(("terraform.tfvars.example", templates::AZURE_TFVARS_EXAMPLE));
            files.push((
                ".github/workflows/azure-deploy.yml",
                templates::AZURE_DEPLOY_WORKFLOW,
            ));
            files.push(("azure-cutover.sh", templates::AZURE_CUTOVER_SCRIPT));
        }
        Target::AwsAppRunner => {
            files.push(("main.tf", templates::AWS_APP_RUNNER_MAIN_TF));
            files.push(("variables.tf", templates::AWS_APP_RUNNER_VARIABLES_TF));
            files.push(("outputs.tf", templates::AWS_APP_RUNNER_OUTPUTS_TF));
            files.push((
                "terraform.tfvars.example",
                templates::AWS_APP_RUNNER_TFVARS_EXAMPLE,
            ));
        }
        Target::AwsEcs => {
            files.push(("main.tf", templates::AWS_ECS_MAIN_TF));
            files.push(("variables.tf", templates::AWS_ECS_VARIABLES_TF));
            files.push(("outputs.tf", templates::AWS_ECS_OUTPUTS_TF));
            files.push((
                "terraform.tfvars.example",
                templates::AWS_ECS_TFVARS_EXAMPLE,
            ));
            files.push((
                ".github/workflows/aws-deploy.yml",
                templates::AWS_DEPLOY_WORKFLOW,
            ));
        }
        Target::GcpCloudRun => {
            files.push(("main.tf", templates::GCP_CLOUD_RUN_MAIN_TF));
            files.push(("variables.tf", templates::GCP_CLOUD_RUN_VARIABLES_TF));
            files.push(("outputs.tf", templates::GCP_CLOUD_RUN_OUTPUTS_TF));
            files.push((
                "terraform.tfvars.example",
                templates::GCP_CLOUD_RUN_TFVARS_EXAMPLE,
            ));
            files.push((
                ".github/workflows/gcp-deploy.yml",
                templates::GCP_DEPLOY_WORKFLOW,
            ));
        }
        Target::Kubernetes => files.extend(KUBERNETES_FILES),
        Target::Default => {}
    }
    files
}

/// The fixed files of the Kubernetes target: a Helm chart and a Kustomize
/// base. Each role also gets a Kustomize component; see
/// [`crate::release_roles::kustomize_files`].
const KUBERNETES_FILES: [(&str, &str); 14] = [
    ("deploy/helm/Chart.yaml", templates::HELM_CHART),
    ("deploy/helm/values.yaml", templates::HELM_VALUES),
    ("deploy/helm/.helmignore", templates::HELM_IGNORE),
    (
        "deploy/helm/templates/_helpers.tpl",
        templates::HELM_HELPERS,
    ),
    (
        "deploy/helm/templates/deployment.yaml",
        templates::HELM_DEPLOYMENT,
    ),
    (
        "deploy/helm/templates/rollout.yaml",
        templates::HELM_ROLLOUT,
    ),
    ("deploy/helm/templates/canary.yaml", templates::HELM_CANARY),
    (
        "deploy/helm/templates/service.yaml",
        templates::HELM_SERVICE,
    ),
    (
        "deploy/helm/templates/ingress.yaml",
        templates::HELM_INGRESS,
    ),
    ("deploy/helm/templates/hpa.yaml", templates::HELM_HPA),
    ("deploy/helm/templates/pdb.yaml", templates::HELM_PDB),
    (
        "deploy/helm/templates/podmonitor.yaml",
        templates::HELM_POD_MONITOR,
    ),
    ("deploy/helm/templates/NOTES.txt", templates::HELM_NOTES),
    (
        "deploy/kustomize/base/kustomization.yaml",
        templates::KUSTOMIZATION,
    ),
];

/// The Kubernetes part of the next steps. Helm rejects a release name with
/// `_`, so the command uses [`k8s_name`].
fn kubernetes_next_steps(project_name: &str) -> String {
    format!(
        "\n  Kubernetes:\n     Push the image to your registry. Then:\n       helm upgrade \
         --install {name} deploy/helm --set image.repository=<registry>/{name} --set \
         image.tag=<tag> --set 'trustedHosts[0]=<your-domain>'\n     or, with your overlay of the base:\n       kubectl apply -k \
         <your-overlay>\n     Run `autumn slo generate` for SLO alerts and canary analysis. See \
         docs/guide/kubernetes.md.",
        name = k8s_name(project_name)
    )
}

/// A DNS-1123 name for Kubernetes objects: lowercase, `-` for `_`, at most
/// 53 characters (the Helm release-name limit).
fn k8s_name(project_name: &str) -> String {
    let name: String = project_name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(53)
        .collect();
    name.trim_matches('-').to_owned()
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
