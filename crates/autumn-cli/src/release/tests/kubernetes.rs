//! Probe paths, the `kubernetes` target and one workload per role.

use super::*;

// ── probe paths (issue #3066) ─────────────────────────────────────────────

/// Every release target. Add a new `Target` here and in
/// `probe_expectations`, which has no wildcard arm.
const ALL_TARGETS: [Target; 8] = [
    Target::Default,
    Target::Fly,
    Target::DockerCompose,
    Target::AzureContainerApps,
    Target::AwsAppRunner,
    Target::AwsEcs,
    Target::GcpCloudRun,
    Target::Kubernetes,
];

/// The probes each target must render, as `(file, block marker, needle)`.
/// `/ready` gates traffic. `/live` triggers a restart. `/startup` holds
/// a new instance until startup is complete.
fn probe_expectations(target: Target) -> &'static [(&'static str, &'static str, &'static str)] {
    // The Docker HEALTHCHECK uses /startup. It fails until startup is
    // complete, so `compose up --wait` and `service_healthy` wait. After
    // that it does not fail on a dependency, so Swarm does not replace
    // containers during a database outage.
    const DOCKER_HEALTHCHECK: (&str, &str, &str) = (
        "Dockerfile",
        "${AUTUMN_HEALTHCHECK_URL:-",
        "localhost:3000/startup",
    );
    match target {
        Target::Default | Target::DockerCompose => &[DOCKER_HEALTHCHECK],
        Target::Fly => &[
            DOCKER_HEALTHCHECK,
            ("fly.toml", "[[http_service.checks]]", r#"path = "/ready""#),
            ("fly.toml", "[checks.live]", r#"path = "/live""#),
        ],
        Target::AwsEcs => &[
            DOCKER_HEALTHCHECK,
            ("main.tf", "health_check {", r#"path = "/ready""#),
            // The bootstrap container must pass the same check.
            ("main.tf", "command = [", "location /ready"),
        ],
        // The real path is set by the cutover call in
        // docs/guide/deployment.md. The bootstrap image only serves "/".
        Target::AwsAppRunner => &[
            DOCKER_HEALTHCHECK,
            ("main.tf", "health_check_configuration {", r#"path = "/""#),
        ],
        Target::GcpCloudRun => &[
            DOCKER_HEALTHCHECK,
            // The startup probe is Cloud Run's only traffic gate, so it
            // uses /ready.
            ("main.tf", "startup_probe {", r#"path = "/ready""#),
            ("main.tf", "liveness_probe {", r#"path = "/live""#),
        ],
        Target::AzureContainerApps => &[
            DOCKER_HEALTHCHECK,
            ("main.tf", "startup_probe {", r#"path = "/startup""#),
            ("main.tf", "readiness_probe {", r#"path = "/ready""#),
            ("main.tf", "liveness_probe {", r#"path = "/live""#),
        ],
        Target::Kubernetes => &[
            DOCKER_HEALTHCHECK,
            (KUSTOMIZE_DEPLOYMENT, "startupProbe:", "path: /startup"),
            (KUSTOMIZE_DEPLOYMENT, "readinessProbe:", "path: /ready"),
            (KUSTOMIZE_DEPLOYMENT, "livenessProbe:", "path: /live"),
            (HELM_VALUES, "probes:", "startupPath: /startup"),
            (HELM_VALUES, "probes:", "readyPath: /ready"),
            (HELM_VALUES, "probes:", "livePath: /live"),
        ],
    }
}

/// Render `target` and return each generated file as `(name, content)`.
fn render_target(target: Target, workers: Workers) -> Vec<(String, String)> {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, target, workers)
        .unwrap()
        .into_iter()
        .map(|name| {
            let content = fs::read_to_string(dir.join(&name))
                .unwrap_or_else(|err| panic!("read generated {name}: {err}"))
                .replace("\r\n", "\n");
            (name, content)
        })
        .collect()
}

/// The text from `marker` to the first `}` or blank line, with all
/// whitespace runs collapsed to one space.
fn probe_block(content: &str, marker: &str) -> Option<String> {
    let start = content.find(marker)?;
    let rest = &content[start..];
    let end = [rest.find('}'), rest.find("\n\n")]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(rest.len());
    Some(rest[..end].split_whitespace().collect::<Vec<_>>().join(" "))
}

#[test]
fn release_templates_probe_ready_for_traffic_and_live_for_liveness() {
    for target in ALL_TARGETS {
        let files = render_target(target, InWeb);
        for &(file, marker, needle) in probe_expectations(target) {
            let content = &files
                .iter()
                .find(|(name, _)| name == file)
                .unwrap_or_else(|| panic!("{target:?} must generate {file}"))
                .1;
            let block = probe_block(content, marker).unwrap_or_else(|| {
                panic!("{target:?}: {file} must contain `{marker}`:\n{content}")
            });
            assert!(
                block.contains(needle),
                "{target:?}: the `{marker}` block in {file} must contain `{needle}`, \
                     got: {block}"
            );
        }
        // No restart probe may use /ready or /startup: a drain or a slow
        // dependency would then restart the instance.
        for (name, content) in &files {
            for marker in ["liveness_probe {", "[checks."] {
                for (at, _) in content.match_indices(marker) {
                    let block = probe_block(&content[at..], marker).unwrap_or_default();
                    assert!(
                        !block.contains("/ready") && !block.contains("/startup"),
                        "{target:?}: a liveness probe in {name} must use /live, got: {block}"
                    );
                }
            }
        }
    }
}

#[test]
fn all_targets_lists_every_cli_target() {
    // The parse error names every CLI target. Each one must be in
    // ALL_TARGETS, so a new target cannot skip the probe tests.
    let err = "not-a-target".parse::<Target>().unwrap_err();
    let names: Vec<&str> = err.split('\'').skip(3).step_by(2).collect();
    assert!(names.len() >= 6, "cannot read target names from: {err}");
    for name in &names {
        let target: Target = name
            .parse()
            .unwrap_or_else(|e| panic!("`{name}` from the error must parse: {e}"));
        assert!(
            ALL_TARGETS.contains(&target),
            "ALL_TARGETS must contain {target:?}"
        );
    }
    // `Target::Default` has no CLI name, so count it separately.
    assert_eq!(
        ALL_TARGETS.len(),
        names.len() + 1,
        "ALL_TARGETS must hold each target once"
    );
}

#[test]
fn release_templates_never_probe_the_health_alias() {
    // `/health` is a transitional alias. Probes use `/ready` or `/live`.
    // Only the production config may name it, to configure the alias.
    let mut renders: Vec<_> = ALL_TARGETS
        .into_iter()
        .map(|target| (target, render_target(target, InWeb)))
        .collect();
    renders.push((
        Target::DockerCompose,
        render_target(Target::DockerCompose, Split),
    ));
    for (target, files) in renders {
        for (name, content) in files {
            if name == "autumn.production.toml.example" {
                continue;
            }
            // This also rejects `/actuator/health`, which fails when a
            // dependency is down, as `/health` does.
            assert!(
                !content.contains("/health"),
                "{target:?}: {name} must not use the /health alias for a probe:\n{content}"
            );
        }
    }
}

// ── kubernetes target (issue #3069) ──────────────────────────────────────

const KUSTOMIZE_DEPLOYMENT: &str = "deploy/kustomize/components/combined/deployment.yaml";
const HELM_VALUES: &str = "deploy/helm/values.yaml";

fn kubernetes_file(files: &[(String, String)], name: &str) -> String {
    files
        .iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("kubernetes target must generate {name}"))
        .1
        .clone()
}

#[test]
fn kubernetes_parses_from_the_cli_name() {
    assert_eq!("kubernetes".parse::<Target>(), Ok(Target::Kubernetes));
    assert!(!is_terraform_target(Target::Kubernetes));
}

#[test]
fn kubernetes_target_writes_a_helm_chart_and_a_kustomize_base() {
    let names: Vec<_> = render_target(Target::Kubernetes, InWeb)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    for expected in [
        "Dockerfile",
        "deploy/helm/Chart.yaml",
        "deploy/helm/values.yaml",
        "deploy/helm/.helmignore",
        "deploy/helm/templates/_helpers.tpl",
        "deploy/helm/templates/deployment.yaml",
        "deploy/helm/templates/rollout.yaml",
        "deploy/helm/templates/canary.yaml",
        "deploy/helm/templates/service.yaml",
        "deploy/helm/templates/ingress.yaml",
        "deploy/helm/templates/hpa.yaml",
        "deploy/helm/templates/pdb.yaml",
        "deploy/helm/templates/podmonitor.yaml",
        "deploy/helm/templates/NOTES.txt",
        "deploy/kustomize/base/kustomization.yaml",
        "deploy/kustomize/components/combined/kustomization.yaml",
        KUSTOMIZE_DEPLOYMENT,
        "deploy/kustomize/components/combined/service.yaml",
        "deploy/kustomize/components/combined/ingress.yaml",
        "deploy/kustomize/components/combined/pdb.yaml",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "missing {expected}: {names:?}"
        );
    }
}

#[test]
fn kubernetes_next_steps_use_a_helm_safe_release_name() {
    let steps = kubernetes_next_steps("my_shop");
    assert!(
        steps.contains("helm upgrade --install my-shop deploy/helm"),
        "{steps}"
    );
    assert!(!steps.contains("my_shop"), "{steps}");
}

#[test]
fn kubernetes_names_are_dns_safe() {
    assert_eq!(k8s_name("My_App"), "my-app");
    assert_eq!(k8s_name("app_"), "app");
    assert_eq!(k8s_name(&"a".repeat(80)).len(), 53);
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my_shop");
    init(&dir, "my_shop", false, Target::Kubernetes, InWeb).unwrap();
    let chart = fs::read_to_string(dir.join("deploy/helm/Chart.yaml")).unwrap();
    // Compare whole lines: a Windows checkout gives the templates CRLF.
    assert!(chart.lines().any(|l| l == "name: my-shop"), "{chart}");
    let pdb =
        fs::read_to_string(dir.join("deploy/kustomize/components/combined/pdb.yaml")).unwrap();
    assert!(
        pdb.lines().any(|l| l.trim() == "name: my-shop-combined"),
        "{pdb}"
    );
}

/// The generated files keep no release placeholder. Helm actions have a
/// space or a dash after the braces, so they do not match.
#[test]
fn kubernetes_output_keeps_no_placeholder() {
    for split in [false, true] {
        for (name, content) in render_target(Target::Kubernetes, Workers::from_flag(split)) {
            let mut rest = content.as_str();
            while let Some(start) = rest.find("{{") {
                let after = &rest[start + 2..];
                let end = after.find("}}").unwrap_or(after.len());
                let token = &after[..end];
                assert!(
                    token.is_empty() || !token.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                    "{name} kept {{{{{token}}}}}"
                );
                rest = &after[end..];
            }
        }
    }
}

#[test]
fn kubernetes_grace_period_is_longer_than_the_drain_window() {
    let files = render_target(Target::Kubernetes, InWeb);
    let deployment = kubernetes_file(&files, KUSTOMIZE_DEPLOYMENT);
    let number_after = |needle: &str| -> u64 {
        let at = deployment
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} missing:\n{deployment}"));
        deployment[at + needle.len()..]
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap()
    };
    let grace = number_after("terminationGracePeriodSeconds:");
    let pre_stop = number_after("command: [\"sleep\",");
    let prestop_grace = number_after("AUTUMN_SERVER__PRESTOP_GRACE_SECS\n");
    let shutdown = number_after("AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS\n");
    assert!(
        grace > pre_stop + prestop_grace + shutdown,
        "grace {grace} must exceed {pre_stop} + {prestop_grace} + {shutdown}"
    );
    assert_eq!(grace, 50);

    let helpers = kubernetes_file(&files, "deploy/helm/templates/_helpers.tpl");
    assert!(helpers.contains(
        "add $s.preStopSleepSeconds $s.prestopGraceSeconds $s.shutdownTimeoutSeconds $s.bufferSeconds"
    ));
    assert!(helpers.contains("fail \"shutdown.bufferSeconds must be 1 or more"));
    assert!(
        helpers.contains("terminationGracePeriodSeconds: {{ include \"app.gracePeriod\" $root }}")
    );
    assert!(helpers.contains("AUTUMN_SERVER__PRESTOP_GRACE_SECS"));
    assert!(helpers.contains("AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS"));
    assert!(helpers.contains("preStop:"));
}

/// The prod profile does not start without trusted hosts, and Prometheus
/// scrapes a pod by its IP.
#[test]
fn kubernetes_manifests_set_trusted_hosts_and_trust_the_pod_ip() {
    let files = render_target(Target::Kubernetes, InWeb);
    let helpers = kubernetes_file(&files, "deploy/helm/templates/_helpers.tpl");
    assert!(helpers.contains("fail \"set trustedHosts"));
    assert!(helpers.contains("AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS"));
    assert!(helpers.contains("fieldPath: status.podIP"));
    assert!(helpers.contains("$(POD_IP)"));
    let deployment = kubernetes_file(&files, KUSTOMIZE_DEPLOYMENT);
    assert!(deployment.contains("value: \"my-app.example.com,$(POD_IP)\""));
    let pod_ip = deployment.find("name: POD_IP").expect("POD_IP");
    let hosts = deployment
        .find("AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS")
        .expect("hosts");
    assert!(
        pod_ip < hosts,
        "POD_IP must come first, so $(POD_IP) expands"
    );
    assert!(kubernetes_next_steps("my_shop").contains("trustedHosts[0]=<your-domain>"));
}

#[test]
fn kubernetes_manifests_have_a_pod_disruption_budget() {
    let files = render_target(Target::Kubernetes, InWeb);
    for name in [
        "deploy/helm/templates/pdb.yaml",
        "deploy/kustomize/components/combined/pdb.yaml",
    ] {
        let pdb = kubernetes_file(&files, name);
        assert!(pdb.contains("kind: PodDisruptionBudget"), "{name}");
        assert!(pdb.contains("maxUnavailable:"), "{name}");
    }
    let component = kubernetes_file(
        &files,
        "deploy/kustomize/components/combined/kustomization.yaml",
    );
    assert!(component.contains("- pdb.yaml"), "{component}");
}

/// The chart reads the keys that `autumn slo generate` writes to
/// deploy/slo/helm-values.yaml.
#[test]
fn kubernetes_chart_wires_rollout_analysis_to_the_slo_templates() {
    let files = render_target(Target::Kubernetes, InWeb);
    let values = kubernetes_file(&files, HELM_VALUES);
    for key in ["templateName:", "maxBurnRate: 14.4", "metricTemplates:"] {
        assert!(values.contains(key), "values.yaml needs analysis {key}");
    }
    let rollout = kubernetes_file(&files, "deploy/helm/templates/rollout.yaml");
    assert!(rollout.contains("kind: Rollout"));
    assert!(rollout.contains("$.Values.analysis.templateName"));
    assert!(rollout.contains("name: canary-hash"));
    assert!(rollout.contains("podTemplateHashValue: Latest"));
    let helpers = kubernetes_file(&files, "deploy/helm/templates/_helpers.tpl");
    assert!(helpers.contains("fieldPath: metadata.labels['rollouts-pod-template-hash']"));
    let canary = kubernetes_file(&files, "deploy/helm/templates/canary.yaml");
    assert!(canary.contains("kind: Canary"));
    assert!(canary.contains("range $.Values.analysis.metricTemplates"));
    assert!(canary.contains("max: {{ $.Values.analysis.maxBurnRate }}"));
    let deployment = kubernetes_file(&files, "deploy/helm/templates/deployment.yaml");
    assert!(deployment.contains("fail \"set rollout.enabled or flagger.enabled, not both\""));
}
// ── one workload per role ────────────────────────────────────────────────

/// The app of the golden copy: `web`, `worker` and the `marketing` preset.
const GOLDEN_ROLES_TOML: &str = "[roles.marketing]\nbase = \"web\"\nmount = [\"marketing\"]\n";

/// Render `target` for a project named `demo_app` with `autumn_toml`.
fn render_demo(
    target: Target,
    autumn_toml: Option<&str>,
    split: bool,
    roles: &[&str],
) -> Result<Vec<(String, String)>, ReleaseError> {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "demo_app");
    if let Some(text) = autumn_toml {
        fs::write(dir.join("autumn.toml"), text).unwrap();
    }
    let roles: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
    // A Windows checkout gives the templates CRLF line ends.
    plan_output(&dir, "demo_app", target, Workers::from_flag(split), &roles).map(|files| {
        files
            .into_iter()
            .map(|(name, content)| (name, content.replace("\r\n", "\n")))
            .collect()
    })
}

fn golden_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/release")
}

/// Compare the `deploy/` files with `tests/golden/release/<case>`. Set
/// `UPDATE_GOLDEN=1` to write them.
fn assert_matches_golden(case: &str, files: &[(String, String)]) {
    let dir = golden_root().join(case);
    let deploy: Vec<&(String, String)> = files
        .iter()
        .filter(|(n, _)| n.starts_with("deploy/"))
        .collect();
    if std::env::var("UPDATE_GOLDEN").is_ok() {
        let _ = fs::remove_dir_all(&dir);
        for (name, content) in &deploy {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
    }
    for (name, content) in &deploy {
        let path = dir.join(name);
        let golden = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("missing golden {}: {e}", path.display()))
            .replace("\r\n", "\n");
        assert_eq!(
            content.replace("\r\n", "\n"),
            golden,
            "{name} differs from its golden file. If the change is intended, run \
                 `UPDATE_GOLDEN=1 cargo test -p autumn-cli golden` and review the diff."
        );
    }
    let mut on_disk = Vec::new();
    let mut stack = vec![dir.clone()];
    while let Some(at) = stack.pop() {
        for entry in fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(&dir).unwrap();
                on_disk.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    for name in on_disk {
        assert!(
            deploy.iter().any(|(n, _)| *n == name),
            "golden {case}/{name} is no longer generated; remove it"
        );
    }
}

#[test]
fn kubernetes_golden_web_worker_and_a_named_role() {
    let files = render_demo(Target::Kubernetes, Some(GOLDEN_ROLES_TOML), false, &[]).unwrap();
    assert_matches_golden("kubernetes-roles", &files);
}

#[test]
fn kubernetes_golden_combined() {
    let files = render_demo(Target::Kubernetes, None, false, &[]).unwrap();
    assert_matches_golden("kubernetes-combined", &files);
}

#[test]
fn kubernetes_presets_give_one_workload_per_role() {
    let files = render_demo(Target::Kubernetes, Some(GOLDEN_ROLES_TOML), false, &[]).unwrap();
    let values = kubernetes_file(&files, HELM_VALUES);
    for (role, http) in [("web", true), ("worker", false), ("marketing", true)] {
        assert!(
            values.contains(&format!(
                "  {role}:\n    enabled: true\n    servesHttp: {http}\n"
            )),
            "{role}: {values}"
        );
    }
    assert!(!values.contains("combined:"), "{values}");
    let base = kubernetes_file(&files, "deploy/kustomize/base/kustomization.yaml");
    assert!(
        base.contains(
            "components:\n  - ../components/web\n  - ../components/worker\n  - \
                 ../components/marketing\n"
        ),
        "{base}"
    );
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert!(names.contains(&"deploy/kustomize/components/marketing/service.yaml"));
    assert!(!names.contains(&"deploy/kustomize/components/worker/service.yaml"));
    let worker = kubernetes_file(&files, "deploy/kustomize/components/worker/deployment.yaml");
    assert!(worker.contains("value: worker\n"), "{worker}");
    assert!(
        worker.contains("path: /live"),
        "a worker keeps its liveness probe"
    );
    assert!(
        worker.contains("path: /ready"),
        "a worker keeps its readiness probe"
    );
}

#[test]
fn kubernetes_default_app_gets_one_combined_role() {
    let files = render_demo(Target::Kubernetes, None, false, &[]).unwrap();
    let values = kubernetes_file(&files, HELM_VALUES);
    assert!(values.contains("roles:\n  combined:\n    enabled: true\n    servesHttp: true\n"));
    let base = kubernetes_file(&files, "deploy/kustomize/base/kustomization.yaml");
    assert!(
        base.contains("components:\n  - ../components/combined\n"),
        "{base}"
    );
}

#[test]
fn kubernetes_split_workers_gives_web_and_worker() {
    let files = render_demo(Target::Kubernetes, None, true, &[]).unwrap();
    let values = kubernetes_file(&files, HELM_VALUES);
    assert!(values.contains("  web:\n"), "{values}");
    assert!(values.contains("  worker:\n"), "{values}");
    assert!(!values.contains("combined:"), "{values}");
}

#[test]
fn kubernetes_explicit_roles_win() {
    let files = render_demo(
        Target::Kubernetes,
        Some(GOLDEN_ROLES_TOML),
        false,
        &["marketing"],
    )
    .unwrap();
    let base = kubernetes_file(&files, "deploy/kustomize/base/kustomization.yaml");
    assert!(
        base.contains("components:\n  - ../components/marketing\nimages:"),
        "{base}"
    );
}

#[test]
fn an_undeclared_role_is_refused_before_any_file_is_written() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "demo_app");
    let err = init_with_roles(
        &dir,
        "demo_app",
        false,
        Target::Kubernetes,
        InWeb,
        &["critical".to_owned()],
    )
    .unwrap_err();
    assert!(matches!(err, ReleaseError::Roles(_)), "{err}");
    assert!(!dir.join("Dockerfile").exists());
}

#[test]
fn helm_templates_give_http_objects_only_to_http_roles() {
    let files = render_demo(Target::Kubernetes, None, false, &[]).unwrap();
    for name in [
        "deploy/helm/templates/service.yaml",
        "deploy/helm/templates/ingress.yaml",
        "deploy/helm/templates/canary.yaml",
    ] {
        let template = kubernetes_file(&files, name);
        assert!(template.contains("$role.servesHttp"), "{name}");
    }
    let helpers = kubernetes_file(&files, "deploy/helm/templates/_helpers.tpl");
    assert!(helpers.contains("and .root.Values.rollout.enabled .role.servesHttp"));
    assert!(helpers.contains("- name: AUTUMN_ROLE"));
    assert!(helpers.contains("- name: AUTUMN_JOBS__PIN"));
    assert!(helpers.contains("app.kubernetes.io/component: {{ .name }}"));
}

#[test]
fn fly_split_roles_get_one_process_group_each() {
    let files = render_demo(Target::Fly, Some(GOLDEN_ROLES_TOML), false, &[]).unwrap();
    let fly = kubernetes_file(&files, "fly.toml");
    assert!(fly.contains("[processes]\n"), "{fly}");
    assert!(
        fly.contains("  web = \"env AUTUMN_ROLE=web /usr/local/bin/demo_app\"\n"),
        "{fly}"
    );
    assert!(fly.contains("  worker = \"env AUTUMN_ROLE=worker /usr/local/bin/demo_app\"\n"));
    assert!(
        fly.contains("  marketing = \"env AUTUMN_ROLE=marketing"),
        "{fly}"
    );
    assert!(
        fly.contains("[http_service]\n  processes = [\"web\"]\n  internal_port"),
        "{fly}"
    );
    assert!(fly.contains("# marketing serves HTTP too."), "{fly}");
}

#[test]
fn fly_combined_app_has_no_process_groups() {
    let files = render_demo(Target::Fly, None, false, &[]).unwrap();
    let fly = kubernetes_file(&files, "fly.toml");
    assert!(!fly.contains("[processes]"), "{fly}");
    assert!(!fly.contains("processes ="), "{fly}");
    assert!(
        fly.contains("# release_command = \"autumn migrate\"\n\n[http_service]\n  internal_port")
    );
}

#[test]
fn fly_needs_a_role_that_serves_http() {
    let err = render_demo(Target::Fly, None, false, &["worker"]).unwrap_err();
    assert!(err.to_string().contains("serves HTTP"), "{err}");
}

/// The image copies the production example to `/app/autumn.toml`, so it
/// must declare the presets the workloads name, and a shared queue.
#[test]
fn the_runtime_config_declares_the_roles_of_the_workloads() {
    for target in [Target::Kubernetes, Target::Fly] {
        let toml_text = format!("{GOLDEN_ROLES_TOML}[jobs]\nbackend = \"redis\"\n");
        let files = render_demo(target, Some(&toml_text), false, &[]).unwrap();
        let example = kubernetes_file(&files, "autumn.production.toml.example");
        let table: toml::Table = toml::from_str(&example).expect("example parses");
        let presets: std::collections::BTreeMap<String, autumn_web::config::RolePreset> =
            table["roles"].clone().try_into().expect("roles parse");
        assert_eq!(
            presets["marketing"].base,
            autumn_web::config::ProcessRole::Web
        );
        assert_eq!(
            presets["marketing"].mount.as_deref(),
            Some(&["marketing".to_owned()][..])
        );
        assert_eq!(
            table["jobs"]["backend"].as_str(),
            Some("redis"),
            "{example}"
        );
    }
    let split = render_demo(Target::Kubernetes, None, true, &[]).unwrap();
    let example = kubernetes_file(&split, "autumn.production.toml.example");
    let table: toml::Table = toml::from_str(&example).expect("example parses");
    assert_eq!(
        table["jobs"]["backend"].as_str(),
        Some("postgres"),
        "a split app needs a shared queue"
    );
    let combined = render_demo(Target::Kubernetes, None, false, &[]).unwrap();
    let plain = render_demo(Target::Default, None, false, &[]).unwrap();
    assert_eq!(
        kubernetes_file(&combined, "autumn.production.toml.example"),
        kubernetes_file(&plain, "autumn.production.toml.example"),
        "a combined app keeps the example as it is"
    );
}

#[test]
fn roles_flag_is_refused_on_other_targets() {
    let err = render_demo(Target::DockerCompose, None, false, &["web"]).unwrap_err();
    assert!(err.to_string().contains("--roles"), "{err}");
}

#[test]
fn helm_chart_refuses_a_top_level_replica_count() {
    let files = render_demo(Target::Kubernetes, None, false, &[]).unwrap();
    let helpers = kubernetes_file(&files, "deploy/helm/templates/_helpers.tpl");
    assert!(helpers.contains("replicaCount moved to roles.<name>.replicaCount"));
    let values = kubernetes_file(&files, HELM_VALUES);
    assert!(
        !values.lines().any(|l| l.starts_with("replicaCount:")),
        "{values}"
    );
}

#[test]
fn other_targets_ignore_the_roles() {
    let files = render_demo(Target::DockerCompose, Some(GOLDEN_ROLES_TOML), false, &[]).unwrap();
    let compose = kubernetes_file(&files, "docker-compose.yml");
    assert!(!compose.contains("AUTUMN_ROLE"), "{compose}");
}
