//! Topology, role, route group, manifest and queue resolution.

use autumn_web::config::{Role, RolePreset};

use super::runtime_sources::{first_env, first_toml_string, parse_config_bool};
use super::topology::{DoctorDatabaseTopology, DoctorReplicaFallback, FleetTopology};
use super::types::{CheckResult, CheckStatus};

pub(super) fn resolve_database_topology_from_sources<F>(
    env_var: F,
    table: Option<&toml::Table>,
) -> DoctorDatabaseTopology
where
    F: Fn(&str) -> Option<String>,
{
    let database = table
        .and_then(|t| t.get("database"))
        .and_then(toml::Value::as_table);

    let primary_url = first_env(
        &env_var,
        &[
            "AUTUMN_DATABASE__PRIMARY_URL",
            "AUTUMN_DATABASE__URL",
            "DATABASE_URL",
        ],
    )
    .or_else(|| first_toml_string(database, &["primary_url", "url"]));

    // The legacy `database.url` stays its own role, not folded into `primary_url`, so the
    // backend-consistency check sees a `primary_url`/`url` mismatch. The doctor-only
    // `DATABASE_URL` fallback feeds `primary_url` only.
    let legacy_url = first_env(&env_var, &["AUTUMN_DATABASE__URL"])
        .or_else(|| first_toml_string(database, &["url"]));

    let replica_url = first_env(&env_var, &["AUTUMN_DATABASE__REPLICA_URL"])
        .or_else(|| first_toml_string(database, &["replica_url"]));

    let auto_migrate_in_production =
        first_env(&env_var, &["AUTUMN_DATABASE__AUTO_MIGRATE_IN_PRODUCTION"])
            .as_deref()
            .and_then(parse_config_bool)
            .or_else(|| database?.get("auto_migrate_in_production")?.as_bool())
            .unwrap_or(false);

    let replica_fallback = DoctorReplicaFallback::from_config_value(
        first_env(&env_var, &["AUTUMN_DATABASE__REPLICA_FALLBACK"])
            .or_else(|| first_toml_string(database, &["replica_fallback"]))
            .as_deref(),
    );

    DoctorDatabaseTopology {
        primary_url,
        replica_url,
        legacy_url,
        auto_migrate_in_production,
        replica_fallback,
    }
}

/// Resolve the selected process role and jobs backend from the same sources the
/// runtime reads: the `AUTUMN_ROLE` / `AUTUMN_JOBS__BACKEND` env vars take
/// precedence over the top-level `role` / `[jobs] backend` keys in the config
/// table. Defaults to [`ProcessRole::Combined`] and the `"local"` backend.
///
/// The role is an `Err` with the boot error text when it names no role.
///
/// [`ProcessRole::Combined`]: autumn_web::config::ProcessRole::Combined
pub(super) fn resolve_process_role_and_backend(
    table: Option<&toml::Table>,
    env: &dyn autumn_web::config::Env,
) -> (Result<Role, String>, String) {
    resolve_process_role_and_backend_from_sources(
        |key| env.var(key).ok().filter(|value| !value.is_empty()),
        table,
    )
}

pub(super) fn resolve_process_role_and_backend_from_sources<F>(
    env_var: F,
    table: Option<&toml::Table>,
) -> (Result<Role, String>, String)
where
    F: Fn(&str) -> Option<String>,
{
    let role = resolve_process_role_from_sources(&env_var, table);

    let jobs = table
        .and_then(|t| t.get("jobs"))
        .and_then(toml::Value::as_table);
    let backend = first_env(&env_var, &["AUTUMN_JOBS__BACKEND"])
        .or_else(|| first_toml_string(jobs, &["backend"]))
        .unwrap_or_else(|| "local".to_owned());

    (role, backend)
}

/// Resolve the role as the runtime loader does (#3541, #3543).
///
/// The loader parses the TOML `role` first, so a bad one is an error even
/// when `AUTUMN_ROLE` is valid. Then a non-blank `AUTUMN_ROLE` wins. A blank
/// one is unset. The name resolves against `[roles.*]`. An unknown value or a
/// bad preset is an error with the boot error text.
pub(super) fn resolve_process_role_from_sources<F>(
    env_var: &F,
    table: Option<&toml::Table>,
) -> Result<Role, String>
where
    F: Fn(&str) -> Option<String>,
{
    use autumn_web::config::RoleName;
    let configured = match table.and_then(|t| t.get("role")) {
        None => RoleName::default(),
        Some(toml::Value::String(value)) => value
            .parse::<RoleName>()
            .map_err(|err| format!("role: {err}"))?,
        // serde's table form of a unit variant, `role = { web = {} }`. The
        // loader accepts it too.
        Some(toml::Value::Table(table))
            if table.len() == 1
                && table
                    .values()
                    .all(|v| v.as_table().is_some_and(toml::Table::is_empty)) =>
        {
            table
                .keys()
                .next()
                .map_or_else(|| Ok(RoleName::default()), |name| name.parse())
                .map_err(|err| format!("role: {err}"))?
        }
        Some(other) => {
            return Err(format!(
                "role: expected a string, found {}",
                other.type_str()
            ));
        }
    };
    let from_env = env_var("AUTUMN_ROLE")
        .map(|value| RoleName::parse_env_override(&value))
        .transpose()
        .map_err(|err| format!("AUTUMN_ROLE: {err}"))?
        .flatten();
    let roles = resolve_role_presets(table)?;
    // A bad TOML `role` fails even when `AUTUMN_ROLE` is valid, as at boot.
    autumn_web::config::resolve_role(&configured, &roles).map_err(|err| format!("role: {err}"))?;
    let source = if from_env.is_some() {
        "AUTUMN_ROLE"
    } else {
        "role"
    };
    let name = from_env.unwrap_or(configured);
    autumn_web::config::resolve_role(&name, &roles).map_err(|err| format!("{source}: {err}"))
}

/// Read and check `[roles.*]` (#3543) with the loader's own types, so doctor
/// and boot accept the same presets.
pub(super) fn resolve_role_presets(
    table: Option<&toml::Table>,
) -> Result<std::collections::BTreeMap<String, RolePreset>, String> {
    let Some(value) = table.and_then(|t| t.get("roles")) else {
        return Ok(std::collections::BTreeMap::new());
    };
    let roles: std::collections::BTreeMap<String, RolePreset> = value
        .clone()
        .try_into()
        .map_err(|err| format!("roles: {err}"))?;
    autumn_web::config::validate_role_presets(&roles).map_err(|err| err.to_string())?;
    Ok(roles)
}

/// Why `[route_groups] manifest` gave no groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RouteGroupsManifestError {
    /// The file is not there. The row warns, so a typo in the path does not
    /// turn the check off.
    Missing(String),
    /// The file has no `group` keys: it is old, or it is not a route dump.
    NoGroups(String),
    /// The file is not a JSON array of routes.
    Corrupt(String),
}

/// The route groups `[route_groups]` declares: the `group` of each route in
/// the `manifest` file (the `autumn routes --format json` output), else the
/// `declared` list. `Ok(None)`: the section declares nothing.
///
/// # Errors
///
/// A manifest that is missing, has no groups, or is not a JSON array.
pub(super) fn resolve_route_groups<F>(
    table: Option<&toml::Table>,
    read_file: F,
) -> Result<Option<Vec<String>>, RouteGroupsManifestError>
where
    F: Fn(&str) -> Option<String>,
{
    let Some(section) = table
        .and_then(|t| t.get("route_groups"))
        .and_then(toml::Value::as_table)
    else {
        return Ok(None);
    };
    if let Some(path) = section.get("manifest").and_then(toml::Value::as_str) {
        let Some(contents) = read_file(path) else {
            return Err(RouteGroupsManifestError::Missing(format!(
                "route_groups.manifest {path:?} is not there"
            )));
        };
        let routes: Vec<serde_json::Value> = serde_json::from_str(&contents).map_err(|err| {
            RouteGroupsManifestError::Corrupt(format!(
                "route_groups.manifest {path:?} is not `autumn routes --format json` output: {err}"
            ))
        })?;
        let groups: std::collections::BTreeSet<String> = routes
            .iter()
            .filter_map(|route| route.get("group").and_then(serde_json::Value::as_str))
            .map(str::to_owned)
            .collect();
        if groups.is_empty() {
            return Err(RouteGroupsManifestError::NoGroups(format!(
                "route_groups.manifest {path:?} names no route group"
            )));
        }
        return Ok(Some(groups.into_iter().collect()));
    }
    let declared: Vec<String> = section
        .get("declared")
        .and_then(toml::Value::as_array)
        .map(|groups| {
            groups
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok((!declared.is_empty()).then_some(declared))
}

/// `route_group_mounts` row (#3544): each declared route group needs a
/// `[roles.<name>]` preset that mounts it.
///
/// A gap is a warning, so `--strict` fails on it. A built-in role is not
/// counted, as for the derived job tiers. The row passes when no preset sets
/// `mount`, because then every HTTP role serves every group.
pub(super) fn check_route_group_mounts<F>(table: Option<&toml::Table>, read_file: F) -> CheckResult
where
    F: Fn(&str) -> Option<String>,
{
    const NAME: &str = "route_group_mounts";
    let pass = |detail: String| CheckResult {
        name: NAME,
        status: CheckStatus::Pass,
        detail: Some(detail),
        hint: None,
    };
    let Ok(roles) = resolve_role_presets(table) else {
        return pass("skipped: [roles] is invalid; see process_role_backend".to_owned());
    };
    if !roles.values().any(|preset| preset.mount.is_some()) {
        return pass("no [roles.<name>] sets mount; every HTTP role serves every group".to_owned());
    }
    let groups = match resolve_route_groups(table, read_file) {
        Ok(Some(groups)) => groups,
        Ok(None) => {
            return pass(
                "not checked: set [route_groups] manifest or declared to check that each \
                 group has a role"
                    .to_owned(),
            );
        }
        Err(error) => {
            let (status, detail) = match error {
                RouteGroupsManifestError::Corrupt(detail) => (CheckStatus::Fail, detail),
                RouteGroupsManifestError::Missing(detail)
                | RouteGroupsManifestError::NoGroups(detail) => (CheckStatus::Warn, detail),
            };
            return CheckResult {
                name: NAME,
                status,
                detail: Some(detail),
                hint: Some("Regenerate it: autumn routes --format json > <manifest path>"),
            };
        }
    };
    let missing = autumn_web::config::groups_mounted_by_no_preset(&roles, &groups);
    if missing.is_empty() {
        return pass(format!(
            "{} route group(s), each mounted by a role",
            groups.len()
        ));
    }
    let names: Vec<String> = missing.iter().map(|g| format!("{g:?}")).collect();
    CheckResult {
        name: NAME,
        status: CheckStatus::Warn,
        detail: Some(format!(
            "route group(s) {} mounted by no [roles.<name>] preset; no process serves \
             their routes",
            names.join(", ")
        )),
        hint: Some(
            "Add each group to the mount list of a role, or add a role without mount. \
             A built-in role (web, combined) is not counted.",
        ),
    }
}

/// The deploy files that `manifest_roles` reads, relative to the project.
pub(super) const MANIFEST_ROLE_FILES: [&str; 6] = [
    "deploy/helm/values.yaml",
    "fly.toml",
    "docker-compose.yml",
    "docker-compose.yaml",
    "compose.yml",
    "compose.yaml",
];

/// How deep `manifest_roles` walks into the Kustomize tree.
pub(super) const MANIFEST_ROLE_MAX_DEPTH: usize = 6;

/// The Kustomize tree that `manifest_roles` reads.
pub(super) const MANIFEST_ROLE_KUSTOMIZE_DIR: &str = "deploy/kustomize";

/// Read the deploy files for `manifest_roles`, as `(path, content)`. A file
/// that is not there is left out.
pub(super) fn read_manifest_role_files(root: &std::path::Path) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = MANIFEST_ROLE_FILES
        .iter()
        .filter_map(|name| {
            std::fs::read_to_string(root.join(name))
                .ok()
                .map(|text| ((*name).to_owned(), text))
        })
        .collect();
    // The walk does not follow links, so a link loop cannot stop it.
    let mut stack = vec![(root.join(MANIFEST_ROLE_KUSTOMIZE_DIR), 0)];
    let mut kustomize = Vec::new();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < MANIFEST_ROLE_MAX_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext == "yaml" || ext == "yml")
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                kustomize.push((rel.to_string_lossy().replace('\\', "/"), text));
            }
        }
    }
    kustomize.sort();
    // A component that the base does not list is not deployed: a left-over
    // from a role that `autumn release init --force` no longer writes.
    let base = format!("{MANIFEST_ROLE_KUSTOMIZE_DIR}/base/kustomization.yaml");
    let listed = kustomize
        .iter()
        .find(|(name, _)| *name == base)
        .map(|(_, text)| listed_components(text));
    let prefix = format!("{MANIFEST_ROLE_KUSTOMIZE_DIR}/components/");
    files.extend(kustomize.into_iter().filter(|(name, _)| {
        let Some(rest) = name.strip_prefix(&prefix) else {
            return true;
        };
        let component = rest.split('/').next().unwrap_or_default();
        listed
            .as_ref()
            .is_none_or(|listed| listed.iter().any(|c| c == component))
    }));
    files
}

/// The component names that a Kustomize base lists as `../components/<name>`.
pub(super) fn listed_components(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let item = strip_yaml_comment(line).trim().strip_prefix("- ")?.trim();
            let name = item.strip_prefix("../components/")?;
            Some(name.trim_end_matches('/').to_owned())
        })
        .collect()
}

/// The `roles:` keys of a Helm values file, each with its `servesHttp`.
///
/// A line scan, not a YAML parser: a top-level `roles:` line, then each key
/// two spaces in. This is the shape `autumn release init` writes.
pub(super) fn helm_value_roles(text: &str) -> Vec<(String, Option<bool>)> {
    // Each role: its name, its servesHttp, and whether it is off.
    let mut roles: Vec<(String, Option<bool>, bool)> = Vec::new();
    let mut in_roles = false;
    // The indent of the role keys, and of the keys inside a role.
    let mut key_indent: Option<usize> = None;
    let mut field_indent: Option<usize> = None;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let code = strip_yaml_comment(line);
        let trimmed = code.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = code.len() - code.trim_start().len();
        if indent == 0 {
            in_roles = trimmed == "roles:";
            key_indent = None;
            continue;
        }
        if !in_roles {
            continue;
        }
        let key_at = *key_indent.get_or_insert(indent);
        if indent == key_at {
            if let Some(key) = trimmed.strip_suffix(':') {
                roles.push((key.trim_matches(['"', '\'']).to_owned(), None, false));
                field_indent = None;
            }
        } else if indent > key_at && field_indent.is_none_or(|at| at == indent) {
            field_indent = Some(indent);
            let Some(last) = roles.last_mut() else {
                continue;
            };
            if let Some(value) = trimmed.strip_prefix("servesHttp:") {
                last.1 = value.trim().parse().ok();
            } else if let Some(value) = trimmed.strip_prefix("enabled:") {
                last.2 = value.trim() == "false";
            }
        }
    }
    // A role that is off runs nowhere: do not check it.
    roles
        .into_iter()
        .filter(|(_, _, off)| !off)
        .map(|(name, http, _)| (name, http))
        .collect()
}

/// `line` without a YAML or TOML comment. A `#` starts a comment at the start
/// of the line or after a space.
pub(super) fn strip_yaml_comment(line: &str) -> &str {
    if line.trim_start().starts_with('#') {
        return "";
    }
    line.find(" #").map_or(line, |at| &line[..at])
}

/// Each `AUTUMN_ROLE` value in a manifest: `AUTUMN_ROLE=x`, `AUTUMN_ROLE: x`,
/// or `name: AUTUMN_ROLE` and then `value: x`. A templated value is left out.
pub(super) fn autumn_role_values(text: &str) -> Vec<String> {
    const KEY: &str = "AUTUMN_ROLE";
    let clean = |raw: &str| -> Option<String> {
        let value = raw.trim().trim_matches(['"', '\'']).trim();
        let literal = !value.is_empty() && !value.contains('$') && !value.contains("{{");
        literal.then(|| value.to_owned())
    };
    let mut values = Vec::new();
    let mut lines = text
        .lines()
        .map(|line| strip_yaml_comment(line).trim())
        .filter(|l| !l.is_empty())
        .peekable();
    while let Some(line) = lines.next() {
        let line = line.trim_start_matches("- ").trim();
        if line == "name: AUTUMN_ROLE" {
            if let Some(next) = lines.peek()
                && let Some(value) = next.strip_prefix("value:")
            {
                values.extend(clean(value));
            }
            continue;
        }
        // `AUTUMN_ROLE=x`, `AUTUMN_ROLE = "x"` or `AUTUMN_ROLE: x`. The key must
        // be a whole word.
        let mut from = 0;
        while let Some(at) = line[from..].find(KEY).map(|i| i + from) {
            from = at + KEY.len();
            let whole_word = line[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
            let rest = line[from..].trim_start();
            let Some(rest) = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':')) else {
                continue;
            };
            if !whole_word {
                continue;
            }
            let rest = rest.trim_start();
            let value = rest.strip_prefix('"').map_or_else(
                || {
                    rest.split(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                        .next()
                        .unwrap_or_default()
                },
                |quoted| quoted.split('"').next().unwrap_or_default(),
            );
            values.extend(clean(value));
        }
    }
    values
}

/// `manifest_roles` row: each role that a deploy manifest names must be a
/// built-in role or a `[roles.<name>]` preset. A process with an unknown role
/// does not boot.
///
/// It reads the Helm `roles:` keys, `AUTUMN_ROLE` in the Kustomize, Fly and
/// Compose files, and `[[deploy.groups]] role`. A gap is a warning, so
/// `--strict` fails on it. A Helm `servesHttp` that does not match the base of
/// the role is a warning too.
pub(super) fn check_manifest_roles(
    table: Option<&toml::Table>,
    files: &[(String, String)],
) -> CheckResult {
    const NAME: &str = "manifest_roles";
    let pass = |detail: String| CheckResult {
        name: NAME,
        status: CheckStatus::Pass,
        detail: Some(detail),
        hint: None,
    };
    let Ok(presets) = resolve_role_presets(table) else {
        return pass("skipped: [roles] is invalid; see process_role_backend".to_owned());
    };
    // Each role a manifest names: (role, source, servesHttp in Helm values).
    let mut named: Vec<(String, String, Option<bool>)> = Vec::new();
    for (path, text) in files {
        if path.ends_with("helm/values.yaml") {
            for (role, http) in helm_value_roles(text) {
                named.push((role, path.clone(), http));
            }
        } else {
            for role in autumn_role_values(text) {
                named.push((role, path.clone(), None));
            }
        }
    }
    let jobs_backend = table
        .and_then(|t| t.get("jobs"))
        .and_then(|j| j.get("backend"))
        .and_then(toml::Value::as_str)
        .unwrap_or("local");
    let groups = table
        .and_then(|t| t.get("deploy"))
        .and_then(|d| d.get("groups"))
        .and_then(toml::Value::as_array);
    for group in groups.into_iter().flatten() {
        if let Some(role) = group.get("role").and_then(toml::Value::as_str) {
            named.push((role.to_owned(), "[[deploy.groups]]".to_owned(), None));
        }
    }
    if named.is_empty() {
        return pass("no deploy manifest names a role".to_owned());
    }
    let mut problems: Vec<String> = Vec::new();
    for (role, source, http) in &named {
        let resolved = role
            .parse::<autumn_web::config::RoleName>()
            .ok()
            .and_then(|name| autumn_web::config::resolve_role(&name, &presets).ok());
        match resolved {
            None => problems.push(format!("{role:?} ({source}) is not declared")),
            Some(resolved)
                if source == "[[deploy.groups]]"
                    && autumn_web::config::split_role_requires_durable_backend(
                        resolved.guard_base(),
                        jobs_backend,
                    ) =>
            {
                problems.push(format!(
                    "{role:?} ({source}) is a split role on jobs.backend = \"{jobs_backend}\"; \
                     the hosts do not share a queue"
                ));
            }
            Some(resolved) if http.is_some_and(|h| h != resolved.serves_http()) => {
                problems.push(format!(
                    "{role:?} ({source}) has servesHttp: {}, but its base {} {}",
                    http.unwrap_or_default(),
                    resolved.base().as_str(),
                    if resolved.serves_http() {
                        "serves HTTP"
                    } else {
                        "serves no HTTP"
                    }
                ));
            }
            Some(_) => {}
        }
    }
    if problems.is_empty() {
        let mut roles: Vec<&str> = named.iter().map(|(r, _, _)| r.as_str()).collect();
        roles.sort_unstable();
        roles.dedup();
        return pass(format!(
            "{} role(s) in the deploy manifests, each declared: {}",
            roles.len(),
            roles.join(", ")
        ));
    }
    problems.dedup();
    CheckResult {
        name: NAME,
        status: CheckStatus::Warn,
        detail: Some(format!(
            "deploy manifest roles do not match autumn.toml: {}",
            problems.join("; ")
        )),
        hint: Some(
            "Declare each role as [roles.<name>] in autumn.toml, or use combined, web or worker. \
             Regenerate the manifests with `autumn release init --force`.",
        ),
    }
}

/// Resolve the configured queue names and the effective `jobs.pin` for the
/// zero-coverage guard (#1623). `jobs.queues` may be a TOML array (strict) or a
/// `name = weight|table` map (weighted); either way we only need the names.
/// `AUTUMN_JOBS__PIN` (comma-separated) overrides the TOML `jobs.pin` array,
/// mirroring the runtime env override.
pub(super) fn resolve_queues_and_pin(table: Option<&toml::Table>) -> (Vec<String>, Vec<String>) {
    // Keep empty values: a present but empty `AUTUMN_JOBS__PIN` clears the pin (#2290).
    resolve_queues_and_pin_from_sources(|key| std::env::var(key).ok(), table)
}

pub(super) fn resolve_queues_and_pin_from_sources<F>(
    env_var: F,
    table: Option<&toml::Table>,
) -> (Vec<String>, Vec<String>)
where
    F: Fn(&str) -> Option<String>,
{
    let jobs = table
        .and_then(|t| t.get("jobs"))
        .and_then(toml::Value::as_table);

    let mut queues =
        jobs.and_then(|j| j.get("queues"))
            .map_or_else(Vec::new, |value| match value {
                toml::Value::Array(items) => items
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                toml::Value::Table(map) => map.keys().cloned().collect(),
                _ => Vec::new(),
            });
    // With `[jobs.queues]` omitted the runtime still creates the implicit `default` queue, which a
    // pin to another queue leaves uncovered (#1623).
    if queues.is_empty() {
        queues.push("default".to_owned());
    }

    // A present `AUTUMN_JOBS__PIN`, even empty, overrides the TOML pin as at runtime: empty
    // unpins the process so it drains every queue. Only an absent var falls back to TOML (#2290).
    let toml_pin = || {
        jobs.and_then(|j| j.get("pin"))
            .and_then(toml::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let pin = env_var("AUTUMN_JOBS__PIN").map_or_else(toml_pin, |csv| {
        csv.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    });

    (queues, pin)
}

/// Resolve the declared fleet topology (#1756) from `[jobs.fleet] tiers`. Each
/// entry is one worker tier's pin (a TOML array of queue names); an empty array
/// is an unpinned tier that drains every queue. Returns `None` when neither
/// `tiers` nor `[roles.*]` declares a tier, keeping the coverage check
/// informational-only.
///
/// Chosen as a config section (rather than a repeatable CLI flag) because doctor
/// already resolves `jobs.queues` / `jobs.pin` from the merged active-profile
/// table, so the topology lives beside them, is profile-aware, and is checked
/// into the repo as one source of truth for the fleet.
///
/// With no `tiers` (or `tiers = []`), the tiers come from `[roles.*]`
/// (#3543). A derived tier without its own `pin` inherits `jobs_pin`: `run()`
/// passes the pin it resolved, env included. `None` reads `jobs.pin` from
/// `table`.
pub(super) fn resolve_fleet_topology_with_pin(
    table: Option<&toml::Table>,
    jobs_pin: Option<&[String]>,
) -> Option<FleetTopology> {
    // A malformed `[jobs.fleet]` returns `malformed()`, never `None`: the caller reads `None` as
    // "no topology" and passes, while the app refuses to boot with these shapes.
    let jobs = table
        .and_then(|t| t.get("jobs"))
        .and_then(toml::Value::as_table);
    // No `[jobs.fleet] tiers`: derive the tiers from `[roles.*]` (#3543).
    let Some(fleet) = jobs.and_then(|jobs| jobs.get("fleet")) else {
        return derive_fleet_topology(table, jobs_pin);
    };
    let Some(fleet) = fleet.as_table() else {
        return Some(FleetTopology::malformed());
    };
    let Some(declared) = fleet.get("tiers") else {
        return derive_fleet_topology(table, jobs_pin);
    };
    // `tiers = "critical"` — a bare value rather than a list of lists.
    let Some(declared) = declared.as_array() else {
        return Some(FleetTopology::malformed());
    };
    // Each entry must be a list: `tiers = ["critical", "bulk"]` is the flat shape `jobs.pin` uses.
    let mut tiers: Vec<Vec<String>> = Vec::with_capacity(declared.len());
    for entry in declared {
        let Some(tier) = entry.as_array() else {
            return Some(FleetTopology::malformed());
        };
        // Reject non-strings rather than drop them: `tiers = [[1]]` would become an empty tier,
        // which `has_unpinned_tier` reads as draining everything.
        let mut names = Vec::with_capacity(tier.len());
        for name in tier {
            let Some(name) = name.as_str() else {
                return Some(FleetTopology::malformed());
            };
            names.push(name.to_owned());
        }
        tiers.push(names);
    }
    // `tiers = []` declares nothing: derive, as for an absent `tiers`.
    if tiers.is_empty() {
        return derive_fleet_topology(table, jobs_pin);
    }
    Some(FleetTopology {
        tiers,
        malformed: false,
        derived: false,
    })
}

/// [`resolve_fleet_topology_with_pin`] with `jobs.pin` read from `table`.
#[cfg(test)]
pub(super) fn resolve_fleet_topology(table: Option<&toml::Table>) -> Option<FleetTopology> {
    resolve_fleet_topology_with_pin(table, None)
}

/// The fleet topology that `[roles.*]` declares: one tier for each preset that
/// runs job workers. `None` when no preset runs job workers. A bad preset also
/// gives `None`: the `process_role_backend` row fails on it.
pub(super) fn derive_fleet_topology(
    table: Option<&toml::Table>,
    jobs_pin: Option<&[String]>,
) -> Option<FleetTopology> {
    let roles = resolve_role_presets(table).ok()?;
    if let Some(jobs_pin) = jobs_pin {
        let tiers = autumn_web::config::derive_fleet_tiers(&roles, jobs_pin).ok()?;
        return (!tiers.is_empty()).then_some(FleetTopology {
            tiers,
            malformed: false,
            derived: true,
        });
    }
    let jobs_pin: Vec<String> = table
        .and_then(|t| t.get("jobs"))
        .and_then(|jobs| jobs.get("pin"))
        .and_then(toml::Value::as_array)
        .map(|pin| {
            pin.iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let tiers = autumn_web::config::derive_fleet_tiers(&roles, &jobs_pin).ok()?;
    (!tiers.is_empty()).then_some(FleetTopology {
        tiers,
        malformed: false,
        derived: true,
    })
}

/// A `[jobs.fleet] manifest` file doctor could read, whose `queues` array is
/// corrupt in exactly the shape `autumn jobs manifest` refuses to emit (a
/// non-array `queues`, or a non-string element). The reader must be as strict
/// as the emitter (#2419): silently dropping the element narrows the declared
/// set, and the coverage check then Passes a deployment with an uncovered
/// queue — the exact failure the check exists to catch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DeclaredQueuesManifestError {
    /// The `[jobs.fleet] manifest` path whose `queues` array was corrupt.
    pub(super) manifest_path: String,
    /// What was wrong with it.
    pub(super) detail: String,
}

/// Resolve the compiled `#[job(queue = "…")]`-declared queue set for the
/// coverage check (#1756), so doctor's view of "queues that must be drained"
/// matches what the runtime actually drains. Two sources, in precedence order:
///
/// 1. `[jobs.fleet] manifest = "path"` — a jobs manifest the app emits (reusing
///    `effective_drained_queues_from_jobs` on the runtime side), a TOML file with a
///    `queues = [...]` array. This is the ground-truth set the runtime drains.
/// 2. `[jobs.fleet] declared_queues = ["…"]` — an inline list the operator
///    maintains by hand (the MVP path when no manifest is emitted).
///
/// A manifest that reads and parses wins outright, **including** when its
/// `queues` array is empty — that is the app answering "no job-declared queues",
/// not failing to answer. Only a manifest that says nothing at all (absent path,
/// unreadable, unparseable, or no `queues` array) falls through to the inline
/// list.
///
/// A manifest that says something *corrupt* — `queues` present but not an array
/// of strings — is an `Err` naming the path, never a silently narrowed list
/// (#2419). The emitter rejects exactly this shape, so the reader must too.
///
/// Returns an empty `Vec` when neither source is present.
pub(super) fn resolve_declared_queues(
    table: Option<&toml::Table>,
) -> Result<Vec<String>, DeclaredQueuesManifestError> {
    resolve_declared_queues_from_sources(|p| std::fs::read_to_string(p).ok(), table)
}

pub(super) fn resolve_declared_queues_from_sources<F>(
    read_file: F,
    table: Option<&toml::Table>,
) -> Result<Vec<String>, DeclaredQueuesManifestError>
where
    F: Fn(&str) -> Option<String>,
{
    let Some(fleet) = table
        .and_then(|t| t.get("jobs"))
        .and_then(toml::Value::as_table)
        .and_then(|j| j.get("fleet"))
        .and_then(toml::Value::as_table)
    else {
        return Ok(Vec::new());
    };

    // 1. The jobs manifest the app emits (`queues = [...]`). A parsed manifest wins even when
    // `queues` is empty: that is the app's real answer. Only a manifest that says nothing (absent,
    // unreadable, not TOML, no `queues`) falls through; a malformed `queues` is corrupt (#2419).
    if let Some(path) = fleet.get("manifest").and_then(toml::Value::as_str)
        && let Some(contents) = read_file(path)
    {
        match crate::jobs::parse_manifest_queues(&contents) {
            Ok(crate::jobs::ManifestQueues::Present(queues)) => return Ok(queues),
            Ok(crate::jobs::ManifestQueues::Absent)
            | Err(crate::jobs::ManifestQueuesError::NotToml(_)) => {
                // Says nothing: fall through to the inline list.
            }
            Err(crate::jobs::ManifestQueuesError::BadQueuesArray(detail)) => {
                return Err(DeclaredQueuesManifestError {
                    manifest_path: path.to_owned(),
                    detail,
                });
            }
        }
    }

    // 2. The inline `declared_queues` list.
    Ok(fleet
        .get("declared_queues")
        .and_then(toml::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default())
}
