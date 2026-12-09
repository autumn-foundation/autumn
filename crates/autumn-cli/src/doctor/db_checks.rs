//! Table boundary and database role checks.

use super::types::{CheckResult, CheckStatus};

/// Check the table-ownership boundaries (#3549).
///
/// Doctor does not build the app. So the graph rule reads the committed graph
/// that `graph` in `boundaries.toml` names, and the crate rule runs
/// `cargo metadata --offline` with a time budget.
pub(super) fn check_table_boundaries(config_path: &std::path::Path) -> CheckResult {
    use crate::boundaries::{
        DOCTOR_BUDGET, cargo_facts, load_baseline, load_config, load_graph, relative_to_config,
    };
    let config = match load_config(config_path) {
        Ok(config) => config,
        Err(e) => return table_boundaries_result(CheckStatus::Fail, e),
    };
    let graph = config
        .graph
        .as_deref()
        .map(|p| load_graph(&relative_to_config(config_path, p)));
    let dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let facts = cargo_facts(dir, &[], true, Some(DOCTOR_BUDGET));
    let baseline = config
        .baseline
        .as_deref()
        .map(|p| load_baseline(&relative_to_config(config_path, p)))
        .transpose()
        .map(Option::flatten);
    check_table_boundaries_impl(config, graph, facts, baseline)
}

/// The verdict of [`check_table_boundaries`], from its inputs.
///
/// A rule that cannot run warns, so `--strict` does not pass a check that did
/// not happen. A violation warns too. A config that names one table, node or
/// crate in two boundaries equally fails.
pub(super) fn check_table_boundaries_impl(
    config: autumn_web::graph::boundaries::BoundaryConfig,
    graph: Option<Result<autumn_web::graph::manifest::ArchitectureGraph, String>>,
    facts: Result<crate::boundaries::CargoFacts, String>,
    baseline: Result<Option<autumn_web::graph::boundaries::Baseline>, String>,
) -> CheckResult {
    let mut notes = Vec::new();
    let graph = match graph {
        None => {
            notes.push(
                "graph rule not run: set `graph` in boundaries.toml to a committed \
                 architecture graph"
                    .to_owned(),
            );
            None
        }
        Some(Err(e)) => {
            notes.push(format!("graph rule not run: {e}"));
            None
        }
        Some(Ok(graph)) => Some(graph),
    };
    let facts = match facts {
        Ok(facts) => Some(facts),
        Err(e) => {
            notes.push(format!("crate rule not run: {e}"));
            None
        }
    };
    let baseline = match baseline {
        Ok(baseline) => baseline,
        Err(e) => return table_boundaries_result(CheckStatus::Warn, e),
    };
    let (result, _) = match crate::boundaries::evaluate(
        config,
        graph.as_ref(),
        facts.as_ref(),
        baseline.as_ref(),
    ) {
        Ok(evaluated) => evaluated,
        Err(e) => return table_boundaries_result(CheckStatus::Fail, e),
    };
    if result.passes() && notes.is_empty() {
        return CheckResult {
            name: "table_boundaries",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "no new boundary violations ({} known in the baseline, {} pattern warning(s))",
                result.known.len(),
                result.warnings.len()
            )),
            hint: None,
        };
    }
    let mut detail = if result.passes() {
        String::new()
    } else {
        result.render().trim_end().to_owned()
    };
    for note in notes {
        if !detail.is_empty() {
            detail.push('\n');
        }
        detail.push_str(&note);
    }
    table_boundaries_result(CheckStatus::Warn, detail)
}

/// A `table_boundaries` result with the shared hint.
pub(super) const fn table_boundaries_result(status: CheckStatus, detail: String) -> CheckResult {
    CheckResult {
        name: "table_boundaries",
        status,
        detail: Some(detail),
        hint: Some(
            "Run `autumn graph check-boundaries` for the full report. \
             See docs/guide/table-ownership.md",
        ),
    }
}

/// Check the database role of each boundary.
///
/// Doctor reads the catalog with the primary URL and makes the grant plan.
/// Then it connects as each role. Each table in the grant must open. Each
/// other table must give `permission denied`.
pub(super) fn check_database_roles(
    config_path: &std::path::Path,
    primary: Option<&str>,
    roles: Result<std::collections::BTreeMap<String, Result<String, String>>, String>,
) -> CheckResult {
    use crate::db::grants::{RoleProbe, probe_role, read_catalog};
    let mut config = match crate::boundaries::load_config(config_path) {
        Ok(config) => config,
        Err(e) => return database_roles_result(CheckStatus::Fail, e),
    };
    if !config.boundaries.values().any(|b| b.role.is_some()) {
        return database_roles_result(
            CheckStatus::Pass,
            "skipped: no boundary declares a `role`".to_owned(),
        );
    }
    let roles = match roles {
        Ok(roles) => roles,
        Err(e) => return database_roles_result(CheckStatus::Warn, e),
    };
    let Some(primary) = primary else {
        return database_roles_result(CheckStatus::Warn, "not checked: no database URL".to_owned());
    };
    let dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    match crate::boundaries::cargo_facts(dir, &[], true, Some(crate::boundaries::DOCTOR_BUDGET)) {
        Ok(facts) => {
            for (krate, owns) in &facts.plugins {
                config.add_plugin(krate, owns);
            }
        }
        Err(e) => {
            return database_roles_result(
                CheckStatus::Warn,
                format!("not checked: plugin tables not read: {e}"),
            );
        }
    }
    // One time limit for the whole check, so a database that stalls cannot
    // hold up doctor.
    let probes = crate::pg::block_on(async {
        tokio::time::timeout(crate::db::grants::DOCTOR_ROLES_BUDGET, async {
            let client = crate::db::grants::connect(primary)
                .await
                .map_err(|e| format!("cannot connect with the primary URL: {e}"))?;
            let catalog = read_catalog(&client).await?;
            let plan =
                autumn_web::graph::grants::plan(&config, &catalog).map_err(|e| e.to_string())?;
            let mut probes = Vec::new();
            for grants in &plan.roles {
                probes.push(match roles.get(&grants.boundary) {
                    None => RoleProbe::unreachable(
                        grants,
                        format!("no [database.roles.{}] in autumn.toml", grants.boundary),
                    ),
                    Some(Err(e)) => RoleProbe::unreachable(grants, e.clone()),
                    Some(Ok(url)) => probe_role(url, grants, &plan.schemas).await,
                });
            }
            Ok::<_, String>(probes)
        })
        .await
        .unwrap_or_else(|_| Err("the database did not answer in time".to_owned()))
    });
    match probes {
        Ok(probes) => database_roles_verdict(&probes),
        Err(e) => database_roles_result(CheckStatus::Warn, format!("not checked: {e}")),
    }
}

/// The findings of one role that show a right it must not have: a table
/// outside its grant, a write on a `may_read` table, a schema it can create
/// in, or a role it can switch to. They add to `status` and `lines`.
pub(super) fn privilege_findings(
    probe: &crate::db::grants::RoleProbe,
    status: &mut CheckStatus,
    lines: &mut Vec<String>,
) {
    let name = &probe.boundary;
    let warn = |status: &mut CheckStatus| {
        if *status == CheckStatus::Pass {
            *status = CheckStatus::Warn;
        }
    };
    let leaks = probe.leaks();
    if !leaks.is_empty() {
        *status = CheckStatus::Fail;
        lines.push(format!(
            "{name}: reads or changes {} table(s) outside its grant: {}",
            leaks.len(),
            join_names(leaks.into_iter())
        ));
    }
    if !probe.exceeds_grant.is_empty() {
        *status = CheckStatus::Fail;
        lines.push(format!(
            "{name}: has a right that the grant does not give on {} \
             `may_read`/`may_write` table(s): {}",
            probe.exceeds_grant.len(),
            join_names(probe.exceeds_grant.iter())
        ));
    }
    if !probe.creates_in.is_empty() {
        warn(status);
        lines.push(format!(
            "{name}: can create objects in schema(s): {}",
            probe.creates_in.join(", ")
        ));
    }
    // `pg_read_all_data` and `pg_write_all_data` reach every table, also
    // through `SET ROLE` with no inherit: that is a leak.
    let all_data: Vec<&str> = probe
        .member_of
        .iter()
        .map(String::as_str)
        .filter(|r| matches!(*r, "pg_read_all_data" | "pg_write_all_data"))
        .collect();
    if !all_data.is_empty() {
        *status = CheckStatus::Fail;
        lines.push(format!(
            "{name}: is a member of {}, which reaches every table",
            all_data.join(", ")
        ));
    }
    if !probe.member_of.is_empty() {
        warn(status);
        lines.push(format!(
            "{name}: is a member of role(s) {}; `SET ROLE` gives their rights",
            probe.member_of.join(", ")
        ));
    }
}

/// The verdict of [`check_database_roles`], from the probes.
///
/// A table outside a grant that a role can read fails. A role that cannot
/// connect, connects as another role, or cannot read its own table warns.
pub(super) fn database_roles_verdict(probes: &[crate::db::grants::RoleProbe]) -> CheckResult {
    use crate::db::grants::Access;
    let mut status = CheckStatus::Pass;
    let mut lines = Vec::new();
    let warn = |status: &mut CheckStatus| {
        if *status == CheckStatus::Pass {
            *status = CheckStatus::Warn;
        }
    };
    for probe in probes {
        let name = &probe.boundary;
        match &probe.connected_as {
            Err(e) => {
                warn(&mut status);
                lines.push(format!("{name}: cannot connect as `{}`: {e}", probe.role));
                continue;
            }
            Ok(user) if *user != probe.role => {
                warn(&mut status);
                lines.push(format!(
                    "{name}: connects as `{user}`, not `{}`",
                    probe.role
                ));
            }
            Ok(_) => {}
        }
        privilege_findings(probe, &mut status, &mut lines);
        let closed: Vec<_> = probe
            .allowed
            .iter()
            .filter(|(_, a)| *a != Access::Allowed)
            .map(|(t, _)| t)
            .collect();
        let readable = probe.allowed.len() - closed.len();
        if !closed.is_empty() {
            warn(&mut status);
            lines.push(format!(
                "{name}: cannot read {} table(s) of its grant: {}",
                closed.len(),
                join_names(closed.into_iter())
            ));
        }
        let unknown: Vec<_> = probe
            .denied
            .iter()
            .filter(|(_, a)| matches!(a, Access::Error(_)))
            .map(|(t, _)| t)
            .collect();
        if !unknown.is_empty() {
            warn(&mut status);
            lines.push(format!(
                "{name}: could not check {} table(s): {}",
                unknown.len(),
                join_names(unknown.into_iter())
            ));
        }
        let refused = probe
            .denied
            .iter()
            .filter(|(_, a)| *a == Access::Denied)
            .count();
        lines.push(format!(
            "{name}: {readable} of {} granted table(s) readable; {refused} of {} other table(s) denied",
            probe.allowed.len(),
            probe.denied.len()
        ));
    }
    database_roles_result(status, lines.join("\n"))
}

pub(super) fn join_names<'a>(
    names: impl Iterator<Item = &'a autumn_web::graph::grants::QualifiedName>,
) -> String {
    names
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) const fn database_roles_result(status: CheckStatus, detail: String) -> CheckResult {
    CheckResult {
        name: "database_roles",
        status,
        detail: Some(detail),
        hint: Some(
            "Run `autumn db grants --apply` after `autumn migrate`. \
             See docs/guide/database-boundaries.md",
        ),
    }
}
