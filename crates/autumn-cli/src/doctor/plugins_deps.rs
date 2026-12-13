//! Plugin residue, dependency policy and applied migration checks.

use std::fmt::Write as _;

use super::topology::diesel_migration_list;
use super::types::{CheckResult, CheckStatus, PluginWiring};

/// Check for orphaned plugin residue: a half-install in either direction, or
/// migrations applied by a plugin that is no longer in the app (issue #1631).
///
/// Pure and injectable, like every other `_impl` check here, so the three
/// findings can be tested without a project on disk or a database.
pub fn check_plugin_residue_impl(wirings: &[PluginWiring]) -> CheckResult {
    let mut failures: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    // A plugin can yield both a wiring finding and an orphaned-migration finding: report both.
    for wiring in wirings {
        let name = &wiring.crate_name;
        match (wiring.dependency, wiring.mount) {
            // A mount with no dependency does not compile, but only a qualified mount proves it:
            // a bare `SearchPlugin::new(` may be the app's own type.
            (false, true) if wiring.mount_qualified => failures.push(format!(
                "{name} is mounted in the builder chain but not declared in [dependencies] — this app does not compile; run `autumn plugin add {name}`, or delete the mount"
            )),
            (true, false) => warnings.push(format!(
                "{name} is declared in [dependencies] but never mounted — {}, or run `autumn plugin remove {name}` to take the dependency back",
                if wiring.community {
                    "`autumn plugin add` writes no mount for a community crate, so add the `.plugin(...)` call from its README".to_owned()
                } else {
                    format!("run `autumn plugin add {name}` to finish the install")
                }
            )),
            // An unqualified mount alone, or both or neither present: nothing to report.
            (false, true | false) | (true, true) => {}
        }
        // Applied migrations are residue only once the plugin is gone from the code.
        if !wiring.dependency && !wiring.mount && !wiring.orphaned_migrations.is_empty() {
            warnings.push(format!(
                "{name} is not installed, but migrations it declares are still recorded as applied: {} — the tables they created are still in the database; `autumn plugin remove {name} --drop-data` reverts them",
                wiring.orphaned_migrations.join(", ")
            ));
        }
    }

    let status = if failures.is_empty() {
        if warnings.is_empty() {
            CheckStatus::Pass
        } else {
            CheckStatus::Warn
        }
    } else {
        CheckStatus::Fail
    };
    if status == CheckStatus::Pass {
        return CheckResult {
            name: "plugin_residue",
            status,
            detail: Some("no orphaned plugin wiring or migrations".into()),
            hint: None,
        };
    }
    // Failures first: a non-compiling app is the finding to act on.
    let detail = failures
        .into_iter()
        .chain(warnings)
        .collect::<Vec<_>>()
        .join("\n");
    CheckResult {
        name: "plugin_residue",
        status,
        detail: Some(detail),
        hint: Some(
            "`autumn plugin list` shows what is installable; `autumn plugin remove <name>` unwires a plugin cleanly",
        ),
    }
}

/// How many findings the dependency check names before it counts the rest.
pub(super) const DEPENDENCY_DETAIL_LIMIT: usize = 10;

/// How many waived ids the single-line clean state names.
pub(super) const DEPENDENCY_WAIVER_NAME_LIMIT: usize = 3;

/// Grade the app's dependency policy evaluation (issue #1633).
///
/// Pure and injectable, like every other `_impl` check here. The verdict is
/// the CI gate's verdict: a denied finding fails, a warned finding warns, and a
/// waived finding is neither.
///
/// The states where the policy could not be evaluated split. A missing auditor
/// or an unfetched database is the stock state of a machine that has not opted
/// in, so those PASS and say so in their detail — `exit_code` promotes any
/// warning to exit 1, and warning there would make `autumn doctor --strict`
/// red for everyone (the rule the `platform_support` check follows). A missing
/// policy file or an audit that produced no verdict is a repository or run
/// problem, and warns.
pub fn check_dependencies_impl(eval: &crate::deps::Evaluation) -> CheckResult {
    use crate::deps::{Evaluation, STALE_AFTER_DAYS};

    let (status, detail, hint) = match eval {
        Evaluation::AuditorMissing { checks } => (
            CheckStatus::Pass,
            format!(
                "not evaluated. cargo-deny is not installed (`cargo install --locked cargo-deny`). Doctor cannot check that deny.toml is valid, so CI can still reject it; {}",
                dependency_checks_phrase(checks)
            ),
            None,
        ),
        Evaluation::DatabaseMissing { checks } => (
            CheckStatus::Pass,
            format!(
                "not evaluated — no local advisory database (`cargo deny fetch db`); {}",
                dependency_checks_phrase(checks)
            ),
            None,
        ),
        Evaluation::NoPolicy => (
            CheckStatus::Warn,
            format!(
                "no {} — the app has no dependency policy, and its CI gate needs one",
                crate::deps::POLICY_FILE
            ),
            Some(
                "copy the `deny.toml` that `autumn new` generates; docs/guide/supply-chain.md explains it",
            ),
        ),
        Evaluation::Unavailable { reason, .. } => (
            CheckStatus::Warn,
            format!("the dependency audit produced no verdict: {reason}"),
            Some(
                "`deny.toml` is the policy both `autumn doctor` and the CI gate read; `cargo deny check` shows the auditor's own error",
            ),
        ),
        Evaluation::Audited {
            findings,
            checks,
            db_age_days,
            auditor,
        } => {
            return grade_dependency_findings(
                findings,
                checks,
                *db_age_days,
                auditor,
                STALE_AFTER_DAYS,
            );
        }
    };
    CheckResult {
        name: "dependencies",
        status,
        detail: Some(detail),
        hint,
    }
}

/// The checks a policy activates.
///
/// Spelled the same way in every state, evaluated or not: this is the fragment
/// a reader — and the scaffold's parity test — compares against the check list
/// the generated CI workflow derives.
pub(super) fn dependency_checks_phrase(checks: &[String]) -> String {
    if checks.is_empty() {
        return "checks: none".to_owned();
    }
    format!("checks: {}", checks.join(", "))
}

/// Grade a completed audit.
pub(super) fn grade_dependency_findings(
    findings: &[crate::deps::Finding],
    checks: &[String],
    db_age_days: Option<u64>,
    auditor: &str,
    stale_after_days: u64,
) -> CheckResult {
    let stale = db_age_days.is_some_and(|age| age > stale_after_days);
    let live: Vec<&crate::deps::Finding> =
        findings.iter().filter(|finding| !finding.waived).collect();
    let blocking = live.iter().filter(|finding| finding.blocking).count();

    let status = if blocking > 0 {
        CheckStatus::Fail
    } else if !live.is_empty() || stale {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };

    let mut context = format!("{auditor}; {}", dependency_checks_phrase(checks));
    if let Some(age) = db_age_days {
        let plural = if age == 1 { "" } else { "s" };
        let _ = write!(context, "; advisory data {age} day{plural} old");
        if stale {
            context.push_str(" (stale)");
        }
    }
    let stale_hint = "`cargo deny fetch db` refreshes the advisory database; the verdict above is only as fresh as that data";
    let finding_hint = "`deny.toml` holds the policy and the waivers; docs/guide/supply-chain.md explains how to fix or waive a finding";

    // Nothing live: one line. Every `autumn new` app carries a waiver, so listing waivers here
    // would make the clean single-line state unreachable.
    if live.is_empty() {
        let waived: Vec<&str> = findings.iter().map(|finding| finding.id.as_str()).collect();
        let summary = if waived.is_empty() {
            "no advisories or policy violations".to_owned()
        } else {
            format!(
                "no live findings; {} waived ({})",
                waived.len(),
                crate::deps::name_some(&waived, DEPENDENCY_WAIVER_NAME_LIMIT)
            )
        };
        return CheckResult {
            name: "dependencies",
            status,
            detail: Some(crate::deps::one_line(&format!("{summary} — {context}"))),
            hint: stale.then_some(stale_hint),
        };
    }

    // Blocking findings first, then warnings, then waivers: what fails CI leads, and the cap
    // below drops the least urgent.
    let mut ordered: Vec<&crate::deps::Finding> = live.clone();
    ordered.sort_by_key(|finding| !finding.blocking);
    ordered.extend(findings.iter().filter(|finding| finding.waived));

    let waived = findings.len() - live.len();
    let plural = if findings.len() == 1 { "" } else { "s" };
    let mut counts = format!("{} finding{plural}", findings.len());
    if blocking > 0 {
        let _ = write!(counts, ", {blocking} blocking");
    }
    if waived > 0 {
        let _ = write!(counts, ", {waived} waived");
    }

    // Findings below the summary line are indented to the column of doctor's `hint:`.
    let mut lines = vec![format!("{counts} — {context}")];
    lines.extend(
        ordered
            .iter()
            .take(DEPENDENCY_DETAIL_LIMIT)
            .map(|finding| format!("   {}", format_dependency_finding(finding))),
    );
    if ordered.len() > DEPENDENCY_DETAIL_LIMIT {
        lines.push(format!(
            "   …and {} more",
            ordered.len() - DEPENDENCY_DETAIL_LIMIT
        ));
    }

    CheckResult {
        name: "dependencies",
        status,
        detail: Some(lines.join("\n")),
        // Stale data undermines the verdict, so its hint outranks the fix-or-waive pointer.
        hint: Some(if stale { stale_hint } else { finding_hint }),
    }
}

/// One finding, as exactly one line of doctor detail.
///
/// Collapsed here as well as in the parser: the cap above counts findings, so
/// a finding that renders as four lines would defeat it.
pub(super) fn format_dependency_finding(finding: &crate::deps::Finding) -> String {
    // A policy violation's id is its code; printing both reads "duplicate low duplicate aes 0.8.4".
    let identity = if finding.id == finding.code {
        finding.code.clone()
    } else {
        format!("{} {}", finding.id, finding.code)
    };
    let mut line = crate::deps::one_line(&format!(
        "{identity} ({}) {} — {}",
        finding.severity.label(),
        finding.package,
        finding.title
    ));
    if finding.waived {
        line.push_str(" (waived)");
    }
    line
}

/// Every migration version the `diesel migration list` output records as
/// applied, oldest first.
///
/// The sibling of [`parse_latest_applied_migration_version`], which only needs
/// the newest: an orphaned plugin migration can sit anywhere in the history,
/// so the residue check needs the whole set.
///
/// [`parse_latest_applied_migration_version`]: super::topology::parse_latest_applied_migration_version
pub(super) fn parse_applied_migration_versions(output: &str) -> Vec<String> {
    parse_applied_migration_tokens(output)
        .map(|token| {
            // `20260720000000_media_rooms` and a bare `20260720000000` both
            // reduce to the version key `__diesel_schema_migrations` uses.
            token
                .split_once('_')
                .map_or(token, |(head, _)| head)
                .to_owned()
        })
        .collect()
}

/// Every `[X] <token>` entry in a `diesel migration list` listing, verbatim.
///
/// Shared by [`parse_applied_migration_versions`] and
/// [`parse_latest_applied_migration_version`] so the two cannot disagree about
/// what "applied" looks like in that output.
///
/// [`parse_latest_applied_migration_version`]: super::topology::parse_latest_applied_migration_version
pub(super) fn parse_applied_migration_tokens(output: &str) -> impl Iterator<Item = &str> {
    output.lines().filter_map(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix("[X]")
            .or_else(|| trimmed.strip_prefix("[x]"))?
            .split_whitespace()
            .next()
    })
}

/// Every applied migration version in the database at `database_url`.
///
/// Best effort, exactly like [`latest_applied_migration_version`]: no `diesel`
/// binary, no database, or a failed invocation all read as "nothing known",
/// which makes the orphaned-migration finding impossible rather than wrong.
///
/// [`latest_applied_migration_version`]: super::topology::latest_applied_migration_version
pub(super) fn applied_migration_versions(database_url: &str) -> Vec<String> {
    diesel_migration_list(database_url)
        .as_deref()
        .map_or_else(Vec::new, parse_applied_migration_versions)
}

/// The wiring state of every first-party plugin (and every community
/// `autumn-plugin-*` dependency) in the project rooted at `root`.
///
/// Everything is read from disk; `applied` is whatever migration history the
/// caller could obtain, and may be empty.
pub(super) fn resolve_plugin_wirings(
    root: &std::path::Path,
    applied: impl FnOnce() -> Vec<String>,
) -> Vec<PluginWiring> {
    let Ok(manifest) = std::fs::read_to_string(root.join("Cargo.toml")) else {
        return Vec::new();
    };
    // The whole `src` tree plus every explicitly-pathed target, not just `main.rs`: a builder
    // chain in `src/app.rs` or `[[bin]] path = "cmd/server.rs"` is correctly wired. `plugin
    // remove` uses the same scan.
    let main_src = read_app_sources(root);
    let masked = crate::rust_source::mask_non_code(&main_src);

    let mut wirings: Vec<PluginWiring> = crate::plugin::catalog::FIRST_PARTY
        .iter()
        .map(|entry| PluginWiring {
            crate_name: entry.crate_name.to_owned(),
            community: false,
            dependency: crate::plugin::install::dependency_present(&manifest, entry.crate_name),
            mount: crate::plugin::install::mount_present(&main_src, entry),
            mount_qualified: crate::plugin::install::mount_call_span(&masked, entry, |argument| {
                argument.contains(entry.mount_arg)
            })
            .is_some(),
            orphaned_migrations: Vec::new(),
        })
        .collect();

    // Reading migration history spawns `diesel` and queries the database, so do it only when a
    // plugin is absent from the code and declares migrations. Nothing on disk records a past
    // install, so a never-installed plugin cannot be told apart from a removed one.
    let candidates: Vec<(usize, Vec<String>)> = wirings
        .iter()
        .enumerate()
        .filter(|(_, wiring)| !wiring.dependency && !wiring.mount)
        .filter_map(|(index, wiring)| {
            let entry = crate::plugin::catalog::lookup(&wiring.crate_name)?;
            if entry.migrations.is_empty() {
                return None;
            }
            Some((
                index,
                entry
                    .migrations
                    .iter()
                    .map(|version| {
                        version
                            .split_once('_')
                            .map_or(*version, |(head, _)| head)
                            .to_owned()
                    })
                    .collect(),
            ))
        })
        .collect();
    if !candidates.is_empty() {
        let applied = applied();
        for (index, declared) in candidates {
            wirings[index].orphaned_migrations = declared
                .into_iter()
                .filter(|version| applied.contains(version))
                .collect();
        }
    }

    // Community crates: the dependency names the crate and the convention names its mount struct.
    // A mount without a dependency is not detectable for them: there is nothing to enumerate.
    for crate_name in community_dependencies(&manifest) {
        let Some(struct_name) = crate::plugin::catalog::community_struct_name(&crate_name) else {
            continue;
        };
        let mount = masked.contains(&struct_name);
        wirings.push(PluginWiring {
            mount,
            // No catalog entry gives a qualified path. `dependency` is always true here, so the
            // `Fail` arm cannot fire.
            mount_qualified: mount,
            crate_name,
            community: true,
            dependency: true,
            orphaned_migrations: Vec::new(),
        });
    }
    wirings
}

/// Every Rust source file a Cargo target in `root` is built from,
/// concatenated: the `src/` tree plus every explicitly-pathed target.
///
/// Cheap and good enough for a presence probe: the caller only asks whether a
/// mount appears anywhere in the app's own sources, and concatenation cannot
/// invent one that is not in some file. Files are read in a stable order and
/// each is newline-terminated, so a probe can never straddle two of them.
pub(super) fn read_app_sources(root: &std::path::Path) -> String {
    let mut out = String::new();
    let mut seen: Vec<std::path::PathBuf> = Vec::new();
    let conventional = crate::plugin::install::rs_files_under(&root.join("src"));
    let explicit = crate::plugin::install::explicit_target_sources(root);
    for path in conventional.into_iter().chain(explicit) {
        if seen.contains(&path) {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(&path) {
            out.push_str(&content);
            out.push('\n');
        }
        seen.push(path);
    }
    out
}

/// Every `[dependencies]` entry following the community `autumn-plugin-<name>`
/// convention.
pub(super) fn community_dependencies(manifest: &str) -> Vec<String> {
    let Ok(table) = toml::from_str::<toml::Table>(manifest) else {
        return Vec::new();
    };
    table
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .map(|deps| {
            deps.keys()
                .filter(|name| crate::plugin::catalog::is_community_name(name))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}
