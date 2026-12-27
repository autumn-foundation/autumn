//! `autumn db scrub` — turn a production database (or an `autumn db backup`
//! artifact) into an anonymized copy that is safe on a laptop or a shared
//! staging box (issue #1602).
//!
//! # Why this exists
//!
//! The moment logical backups ship (#1595), a production copy is one command
//! away from a non-production machine — PII and all. Every peer tool for this
//! job (Greenmask, pgsync + obfuscation config, the PostgreSQL Anonymizer
//! extension, django-scrubber) is **schema-blind**: the developer hand-maintains
//! a column list that silently rots the first time someone adds an `email`
//! column, which is exactly the failure mode that leaks PII.
//!
//! Autumn is not schema-blind. This command classifies columns from three
//! sources, in precedence order:
//!
//! 1. **`[tables.<t>.pii]` in `scrub.toml`** — the developer's explicit
//!    declaration, including the replacement strategy.
//! 2. **`#[encrypted]` model columns** — machine-readable PII semantics the
//!    framework already holds ([`crate::schema::parse::parse_encrypted_columns`]).
//!    A `safe` declaration may **not** override these.
//! 3. **GDPR `ModelRegistration::anonymize("<table>")` registrations** — a
//!    table-level signal, so every non-key column of that table is classified
//!    PII unless explicitly declared `safe`.
//!
//! Everything left over is **unclassified**, and an unclassified column is a
//! hard failure (`ScrubError::Unclassified`) — never a silent pass-through.
//! Because the column universe comes from **introspecting the live database**
//! (not from the config file), a column added yesterday cannot be missing from
//! that universe: adding a column without declaring it breaks the scrub, which
//! is the whole point.
//!
//! # Safety properties
//!
//! - **Fail-closed.** Unclassified, stale (naming a column that no longer
//!   exists), and self-contradictory declarations all refuse before a single row
//!   is touched. The one exception is `--artifact`: the restore must run before
//!   the classification can read the schema it creates, so a refusal after a
//!   restore leaves unscrubbed data in the target — and says so, loudly.
//! - **Production guard.** Writing refuses outside `dev`/`test` without
//!   `--force`, the identical protocol as `autumn db drop`
//!   ([`crate::db::guard_destructive`]).
//! - **Constraint-preserving.** PII on a primary- or foreign-key column is
//!   refused outright (so referential integrity is untouched), `NULL` is refused
//!   on a `NOT NULL` column, a constant replacement is refused on a `UNIQUE`
//!   column, and a `varchar(n)` bound narrows the generated value or refuses.
//! - **Atomic.** Every target is classified before any target is written (so an
//!   undeclared column on one shard cannot leave the topology half anonymized),
//!   and every statement for one database runs in a single transaction: a
//!   half-scrubbed database is never left behind.
//! - **Framework-aware.** Introspection excludes `autumn_*` tables from the
//!   classified universe, so the ones that carry app-supplied payloads (queued
//!   jobs, offline-sync rows, `api_tokens`) are reported separately and emptied
//!   when the app opts in with `[framework] purge`.
//! - **Credential-safe.** No error or report ever embeds a resolved URL.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use autumn_schema_core::Table;

use crate::exit::Exit;
use crate::migrate;
use crate::schema::introspect;

/// Referentially-intact row subsetting (issue #1636). A submodule of the scrub
/// rather than a sibling: a sample is a phase of one scrub transaction, never a
/// command of its own, so no flag combination can emit sampled-but-unscrubbed
/// rows.
pub mod sample;

/// `SQLite` targets (issue #2553): the same classifier, a `SQLite` probe and
/// apply step.
mod sqlite;

mod anonymize;
mod classify;
mod config;
mod error;
mod execute;
mod facts;
mod guard;
mod purge;
mod replace;
mod report;
mod script;

use self::anonymize::{encrypted_columns, scan_anonymize_tables};
use self::classify::unreachable_tables;
pub use self::classify::{ClassificationInputs, EncryptedRewrite, ScrubPlan, build_plan};
pub use self::config::{ScrubConfig, Strategy};
use self::config::{check_purge_list, load_config};
pub use self::error::ScrubError;
use self::execute::{RowTokenRow, ViewRefresh, encrypted_plaintext, execute, resolve_key_ring};
pub use self::facts::{DatabaseFacts, Dialect};
use self::facts::{probe_connection, probe_database_facts, schema_drift};
use self::guard::{
    guard_configured_source, guard_scrub_target, refuse_partial_output, restored_targets,
};
use self::purge::{
    PendingCompaction, compacted_tables, emptying_phases, probe_table_names, purge_statements,
    purged_tables, report_framework_tables,
};
use self::replace::{email_shaped, is_texty, qualified_ident, require_type};
use self::report::{
    COMPACT_LOCK_TIMEOUT, report_plan, report_reclaimed_size, report_sample_outcome,
    report_sample_plan, report_sample_sql, report_triggers, sample_postcondition_statements,
};
use self::script::{
    emptiness_assertion, endpoint_can_come_from_elsewhere, endpoint_mismatch, lock_statements,
    password_free_conninfo, post_commit_fence, psql_connect, psql_connection_assertion,
    psql_connection_terms, replication_role_assertion, session_settings, stated_host_and_port,
    states_multiple_endpoints, target_guard,
};

use super::{quote_ident, quote_literal};

/// The per-app PII declaration file, read from the project root unless
/// `--config` points elsewhere.
pub const SCRUB_CONFIG_FILE: &str = "scrub.toml";

/// Width of the per-row `md5` token, in hex characters.
const TOKEN_HEX_LEN: usize = 32;

/// Width of the per-row `sha256` token used for columns that must stay unique.
const UNIQUE_TOKEN_HEX_LEN: usize = 64;

/// Narrowest token a length-bounded, non-unique column may carry. Below this the
/// column is refused rather than silently truncated.
const MIN_TOKEN_WIDTH: usize = 8;

/// Narrowest token a length-bounded **unique** column may carry: 16 hex
/// characters is 64 bits, so the birthday bound puts a collision beyond any
/// plausible row count. Eight (32 bits) is not enough — it collides in practice
/// around 10⁵ rows, which is a routine table size, and the resulting
/// unique-violation aborts the whole scrub.
const MIN_UNIQUE_TOKEN_WIDTH: usize = 16;

/// The reserved, permanently undeliverable domain scrubbed addresses use
/// (RFC 6761 reserves `.invalid`).
const SCRUB_EMAIL_DOMAIN: &str = "@example.invalid";

// ─── Arguments ──────────────────────────────────────────────────────────────

/// Arguments for `autumn db scrub`.
#[derive(Debug, Clone, Default)]
// Each flag is an independent switch on one run, not a state machine.
#[allow(clippy::struct_excessive_bools)]
pub struct ScrubArgs {
    /// Profile overlay to resolve the connection under (see `db create`).
    pub profile: Option<String>,
    /// Restore this backup run directory (or artifact file) into the resolved
    /// database(s) before scrubbing, closing the backup → scrub → restore loop.
    pub artifact: Option<PathBuf>,
    /// After a successful scrub, write a fresh backup run into this directory —
    /// a scrubbed artifact that can be handed to a teammate.
    pub output: Option<PathBuf>,
    /// Path to the PII declaration file (default: `./scrub.toml`).
    pub config: Option<PathBuf>,
    /// Classify only: report the plan (or the unclassified columns) and write
    /// nothing.
    pub check: bool,
    /// Print the exact SQL the scrub would run and write nothing.
    pub dry_run: bool,
    /// Bypass the production guard (mirrors `autumn db drop --force`).
    pub force: bool,
    /// Bypass the separate guard that refuses to write over the database an
    /// artifact's own non-dev/test profile config declares.
    pub allow_source_overwrite: bool,
    /// Root entities to sample, each `<table>=<count|percent%>` (issue #1636).
    /// Empty means no sampling: the whole scrubbed copy is kept.
    pub sample: Vec<String>,
    /// The seed the sample's row selection is derived from, so the same seed
    /// against the same source data reproduces the identical subset.
    pub seed: u64,
}

// ─── Reporting ──────────────────────────────────────────────────────────────

/// A paste-ready `scrub.toml` fragment declaring every unclassified column, so
/// adopting the command on an existing schema is one copy away.
fn suggested_config_stanza(unclassified: &[String]) -> String {
    use std::fmt::Write as _;

    let mut by_table: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for entry in unclassified {
        if let Some((table, column)) = entry.split_once('.') {
            by_table.entry(table).or_default().push(column);
        }
    }
    let mut out = String::from(
        "# Paste into scrub.toml, then replace `auto` with an explicit strategy\n\
         # (email/name/phone/redact/null/uuid/bytes/json/zero/epoch), or move the\n\
         # column into that table's `safe = [...]` list if it holds no PII.\n",
    );
    for (table, columns) in by_table {
        let _ = write!(out, "\n[tables.{table}.pii]\n");
        for column in columns {
            let _ = writeln!(out, "{column} = \"auto\"");
        }
    }
    out
}

// ─── Entry point ────────────────────────────────────────────────────────────

/// Entry point for `autumn db scrub`. A failure carries a credential-safe
/// message.
pub fn run(args: &ScrubArgs) -> Result<(), Exit> {
    eprintln!("\u{1F342} autumn db scrub\n");
    scrub(args).map_err(|error| scrub_exit(&error))
}

/// The exit for a failed scrub. An unclassified column also prints a config
/// stanza on stdout, after the message, so the message is printed here.
fn scrub_exit(error: &ScrubError) -> Exit {
    // A malformed `.env` prints the same line as every other `autumn db` command.
    if let ScrubError::Backup(backup) = error
        && let super::backup::BackupError::Dotenv(dotenv) = backup.as_ref()
    {
        return dotenv.clone().into();
    }
    if let ScrubError::ConfigFile(config) = error {
        return Exit::failure(config.report_line());
    }
    let message = format!("\u{2717} {error}");
    let ScrubError::Unclassified { columns } = error else {
        return Exit::failure(message);
    };
    eprintln!("{message}");
    // stdout, unlike the diagnostics, so `autumn db scrub --check 2>/dev/null >>
    // scrub.toml` appends a valid stanza.
    println!("{}", suggested_config_stanza(columns));
    Exit::silent(1)
}

fn scrub(args: &ScrubArgs) -> Result<(), ScrubError> {
    let profile = migrate::effective_profile(args.profile.as_deref());
    let writes = !args.check && !args.dry_run;
    if writes {
        guard_scrub_target(&profile, args.force)?;
    }

    // Everything that needs no database is resolved first, so a config or model-file error
    // fails before an `--artifact` restore writes real data. Only schema-dependent refusals
    // can land after it.
    let sources = load_source_classification(args)?;

    let mut targets = super::backup::resolve_all_target_urls(args.profile.as_deref())?;
    let configured = targets.len();
    // Decided before an `--artifact` restore writes anything, so a refusal
    // never lands after real data is in the target.
    let on_sqlite = sqlite::check_targets(args, &targets)?;

    let restored = if let Some(artifact) = &args.artifact {
        let artifact_profile = super::backup::artifact_source_profile(artifact);
        // `--check`/`--dry-run` write nothing. clap already rejects the combination.
        debug_assert!(
            writes,
            "--check/--dry-run must never reach an artifact restore"
        );
        eprintln!(
            "  \u{2139} Artifact provenance: {}.",
            artifact_profile.as_deref().map_or_else(
                || "unknown (no manifest)".to_owned(),
                |p| format!("{p:?} profile")
            )
        );
        // Only the targets the restore will write matter to the guard. A local
        // artifact names them up front; an offsite one is resolved later, so
        // every configured target counts.
        let guarded = super::backup::artifact_labels(artifact).map_or_else(
            || targets.clone(),
            |labels| restored_targets(targets.clone(), &labels),
        );
        // `--output` backs up every configured target, so a partial artifact
        // would package databases the scrub never touched.
        refuse_partial_output(args, guarded.len(), configured)?;
        guard_configured_source(
            artifact_profile.as_deref(),
            &profile,
            Path::new("."),
            &guarded,
            args.allow_source_overwrite,
        )?;
        eprintln!(
            "\u{2500}\u{2500} restoring {} \u{2500}\u{2500}",
            artifact.display()
        );
        let restored_labels = super::backup::restore(&super::backup::RestoreArgs {
            artifact: artifact.clone(),
            profile: args.profile.clone(),
            force: args.force,
            shard: None,
            offsite: false,
        })?;
        // Scrub only what the restore wrote. A partial artifact leaves the
        // other configured shards live, and they are not ours to anonymize.
        targets = restored_targets(targets, &restored_labels);
        refuse_partial_output(args, targets.len(), configured)
            .inspect_err(|_| warn_unscrubbed())?;
        if targets.is_empty() {
            warn_unscrubbed();
            return Err(ScrubError::SourceScan {
                detail: "the restore reported no target it wrote to".to_owned(),
            });
        }
        true
    } else {
        false
    };

    // The rest reads the restored schema, so it cannot run earlier, and a refusal here leaves
    // the artifact's real data in the target.
    let applied = if on_sqlite {
        sqlite::classify_and_apply(args, &profile, &targets, &sources)
    } else {
        classify_and_apply(args, &profile, &targets, &sources)
    };
    applied.inspect_err(|_| {
        if restored {
            warn_unscrubbed();
        }
    })
}

/// Say that a failed run left restored, unscrubbed data in the target.
fn warn_unscrubbed() {
    eprintln!(
        "\n\u{26A0}\u{FE0F}  The artifact was ALREADY RESTORED before this failure, so \
         the target database now holds UNSCRUBBED data.\n  \
         Do not hand it to anyone: fix the problem below and re-run the same \
         command, or drop the database."
    );
}

/// The classification inputs that come from files rather than from the database.
struct SourceClassification {
    config: ScrubConfig,
    encrypted: BTreeMap<String, BTreeMap<String, bool>>,
    anonymize: BTreeSet<String>,
    /// Parsed `--sample` roots. Empty means the whole copy is kept.
    roots: Vec<sample::SampleSpec>,
}

/// Read and validate every file-based classification source, reporting what each
/// one contributed.
///
/// The counts are printed rather than assumed: both automatic sources degrade to
/// empty when the command runs outside the project root (a deployed staging host
/// often has the binary and `scrub.toml` but no source tree), and a silently
/// empty `#[encrypted]` map would also silently disable the "a `safe`
/// declaration may not override `#[encrypted]`" refusal.
fn load_source_classification(args: &ScrubArgs) -> Result<SourceClassification, ScrubError> {
    let config = load_config(args.config.as_deref())?;
    check_purge_list(&config)?;
    let project_root = Path::new(".");
    let has_sources = project_root.join("src").is_dir();
    let declared_encrypted = config
        .tables
        .iter()
        .any(|(_, rule)| !rule.encrypted.is_empty());

    // Without the model source the `#[encrypted]` columns are unknown. One declared `safe`
    // keeps production ciphertext; one given a plaintext strategy becomes unreadable. Refuse
    // unless the declaration names them (and their mode) itself.
    if !has_sources && !declared_encrypted {
        return Err(ScrubError::EncryptedMetadataUnavailable);
    }

    let mut encrypted = encrypted_columns(project_root)?;
    // A declaration supplements the model scan; the model wins where they overlap.
    for (table, rule) in &config.tables {
        for (column, mode) in &rule.encrypted {
            encrypted
                .entry(table.clone())
                .or_default()
                .entry(column.clone())
                .or_insert_with(|| mode.is_deterministic());
        }
    }
    let anonymize = scan_anonymize_tables(&project_root.join("src"))?;

    let encrypted_count: usize = encrypted.values().map(BTreeMap::len).sum();
    eprintln!(
        "  \u{2139} Automatic classification: {encrypted_count} #[encrypted] column(s), \
         {} GDPR anonymize registration(s).",
        anonymize.len()
    );

    // Parsed here so a mistyped `--sample` fails before an `--artifact` restore writes data.
    let roots = args
        .sample
        .iter()
        .map(|spec| sample::parse_spec(spec))
        .collect::<Result<Vec<_>, _>>()?;
    if roots.is_empty() && sources_declare_sampling(&config) {
        eprintln!(
            "  \u{2139} scrub.toml declares [sample] rules, but no --sample root was \
             given \u{2014} the whole copy is kept."
        );
    }

    Ok(SourceClassification {
        config,
        encrypted,
        anonymize,
        roots,
    })
}

/// Whether `scrub.toml` carries any `[sample]` rule at all.
const fn sources_declare_sampling(config: &ScrubConfig) -> bool {
    !config.sample.always_include.is_empty() || !config.sample.never_include.is_empty()
}

/// Classify every target, then — only once every target has classified cleanly —
/// apply the statements.
///
/// The two passes are deliberate and mirror how `autumn db restore` verifies
/// every artifact before touching any database: with a control database plus
/// shards, a single-pass loop would scrub the control database and only then
/// discover that a shard has an undeclared column, leaving the topology half
/// anonymized.
#[allow(clippy::too_many_lines)]
fn classify_and_apply(
    args: &ScrubArgs,
    profile: &str,
    targets: &[(String, String)],
    sources: &SourceClassification,
) -> Result<(), ScrubError> {
    // ── Pass 1: classify everything ─────────────────────────────────────────
    let mut plans = Vec::with_capacity(targets.len());
    for (label, url) in targets {
        let facts = probe_database_facts(url, label, &sources.config)?;

        // A universe the classifier never looked at cannot be reported clean.
        if !facts.other_schemas.is_empty() {
            return Err(ScrubError::UnsupportedSchemas {
                schemas: facts.other_schemas.iter().cloned().collect(),
            });
        }

        let tables = introspect::introspect_postgres(url).map_err(|e| ScrubError::Introspect {
            label: label.clone(),
            detail: e.to_string(),
        })?;

        // A table the connecting role cannot see is absent from the classified
        // universe, and "not classified" must never read as "clean".
        let unreachable = unreachable_tables(&facts, &tables);
        if !unreachable.is_empty() {
            return Err(ScrubError::InaccessibleTables {
                tables: unreachable,
            });
        }

        // Checked before the sample is planned. `INHERITS` does not carry foreign keys down, so
        // the coverage check would call an inheritance child unreachable and advise naming it
        // as a root, which corrupts. Only the sample is refused: the column rewrites reach the
        // child's rows either way.
        if !args.sample.is_empty() && !facts.legacy_inheritance.is_empty() {
            return Err(ScrubError::LegacyInheritance {
                tables: facts.legacy_inheritance,
            });
        }
        // Views whose refresh order cannot be derived: they name relations in a string, or call
        // a function whose body PostgreSQL does not track. Refused before the reachability
        // check below, whose lists come from the graph these views are missing from.
        if !facts.views_reading_by_name.is_empty() {
            return Err(ScrubError::ViewReadsRelationsByName {
                views: facts.views_reading_by_name,
            });
        }
        if !facts.untraceable_view_functions.is_empty() {
            return Err(ScrubError::UntraceableViewFunction {
                views: facts.untraceable_view_functions,
            });
        }
        // A view the dependency walk never reached is never refreshed and keeps its pre-scrub
        // rows. Compared against the flat enumeration rather than the walk's depth limit, so
        // this holds if that limit changes.
        let mut unreachable_views: Vec<String> = facts
            .all_materialized_views
            .iter()
            .filter(|view| !facts.materialized_views.contains(view))
            .cloned()
            .collect();
        if !unreachable_views.is_empty() {
            unreachable_views.sort();
            return Err(ScrubError::UnrefreshableViews {
                views: unreachable_views,
            });
        }
        let plan = build_plan(&ClassificationInputs {
            tables: &tables,
            config: &sources.config,
            encrypted: &sources.encrypted,
            anonymize_tables: &sources.anonymize,
            facts: &facts,
        })?;

        // Resolved before any target is written, so a graph gap on one shard cannot leave the
        // rest of the topology sampled.
        let sampling = if sources.roots.is_empty() {
            None
        } else {
            Some(build_sample_plan_for(args, sources, &tables, &facts)?)
        };

        // Under RLS an `UPDATE` or `DELETE` silently reaches only policy-visible rows, and the
        // run would report a partial scrub as complete. Every kind of write is checked: the
        // rewrites, the framework-table purges (absent from `plan.tables`), and the sample's
        // tables (a pure join table has no PII column, yet the sample reads and deletes it).
        let mut rls: Vec<String> = plan
            .tables
            .iter()
            .map(|t| t.table.clone())
            .chain(
                purge_statements(&facts.framework_tables, &sources.config)
                    .into_iter()
                    .map(|(table, _)| table),
            )
            .chain(
                sampling
                    .iter()
                    .flat_map(sample::SamplePlan::locked_tables)
                    .map(str::to_owned),
            )
            .filter(|t| facts.rls_tables.contains(t))
            .collect();
        rls.sort();
        rls.dedup();
        if !rls.is_empty() {
            return Err(ScrubError::RowLevelSecurity { tables: rls });
        }

        // Before any check that reads `tgenabled` or `ev_enabled`: in replica mode those
        // columns mean the opposite of what the checks assume.
        if facts.replication_role != "origin" {
            return Err(ScrubError::ReplicaSessionRole {
                role: facts.replication_role,
            });
        }

        // The emptying pass runs last, so a rewrite trigger cannot re-fill an emptied table.
        // Its `DELETE` triggers then fire after every rewrite, and an archive trigger on a
        // purged or `never_include` table can copy the removed rows into an already-scrubbed
        // table. No order avoids both (the trigger graph can be cyclic) and a trigger body can
        // write anywhere, so this is refused before anything is written.
        let mut emptying_triggers: Vec<String> =
            purge_statements(&facts.framework_tables, &sources.config)
                .into_iter()
                .map(|(table, _)| table)
                .chain(
                    sampling
                        .iter()
                        .flat_map(|s| s.emptied_tables())
                        .map(|(table, _)| table.to_owned()),
                )
                .filter(|t| facts.delete_triggered_tables.contains(t))
                .collect();
        emptying_triggers.sort();
        emptying_triggers.dedup();
        if !emptying_triggers.is_empty() {
            return Err(ScrubError::EmptyingTriggerLeak {
                tables: emptying_triggers,
            });
        }

        report_plan(label, &plan);
        report_framework_tables(&facts.framework_tables, &sources.config);
        report_triggers(
            &plan,
            &purge_statements(&facts.framework_tables, &sources.config),
            sampling.as_ref(),
            &facts,
        );
        if let Some(sampling) = &sampling {
            report_sample_plan(label, sampling);
        }
        plans.push((label, url, plan, facts, sampling));
    }

    if args.check {
        eprintln!(
            "\n\u{2713} Every column in `public` is classified \u{2014} no unclassified data can leak."
        );
        if !sources.roots.is_empty() {
            eprintln!(
                "\u{2713} Every table is covered by the sample \u{2014} no table would be \
                 emptied unannounced."
            );
        }
        return Ok(());
    }
    if args.dry_run {
        // Refuse before printing anything if a target's `\connect` cannot be printed: without
        // it, a pasted script runs against whatever database the session is already on.
        let unprintable: Vec<String> = plans
            .iter()
            .filter(|(_, url, _, _, _)| password_free_conninfo(url).is_none())
            .map(|(label, _, _, _, _)| (*label).clone())
            .collect();
        if !unprintable.is_empty() {
            return Err(ScrubError::UnprintableTarget {
                targets: unprintable,
            });
        }
        // Refuse a profile this command will not scrub. A dry run skips `guard_scrub_target`,
        // but the printed script's `\connect` names the protected target.
        guard_scrub_target(profile, args.force).map_err(|_| {
            ScrubError::UnprintableProductionTarget {
                profile: profile.to_owned(),
            }
        })?;
        // Refuse a socket target: nothing the server reports identifies the instance behind
        // it. Address and port are NULL, `system_identifier` is copied by physical clones, the
        // port is shared by clusters on different socket directories, and `data_directory` is
        // server-local, so two containers can report the same one.
        let mut ambiguous: Vec<String> = plans
            .iter()
            .filter(|(_, _, _, facts, _)| {
                let e = &facts.endpoint;
                e.address.is_none() && e.port.is_none()
            })
            .map(|(label, _, _, _, _)| (*label).clone())
            .collect();
        ambiguous.sort();
        if !ambiguous.is_empty() {
            return Err(ScrubError::UnprintableAmbiguousTarget { targets: ambiguous });
        }
        // Refuse a TCP target whose conninfo leaves the port to libpq. The reconnect proof pins
        // psql's resolved `:PORT`, which follows `PGPORT`. Accepting any port drops the
        // discriminator; computing it here would mean replicating libpq, service files included.
        let mut portless: Vec<String> = plans
            .iter()
            .filter(|(_, url, _, _, _)| {
                password_free_conninfo(url)
                    .is_some_and(|conninfo| stated_host_and_port(&conninfo).1.is_none())
            })
            .map(|(label, _, _, _, _)| (*label).clone())
            .collect();
        portless.sort();
        if !portless.is_empty() {
            return Err(ScrubError::UnprintablePortlessTarget { targets: portless });
        }
        // Refuse a target whose endpoint can come from `hostaddr` (in the conninfo, the
        // environment or a service file): psql still reports `host` as `:HOST` and has no
        // `:HOSTADDR` to pin, so two such targets can agree on every term the proof states and
        // still be different servers.
        let mut addressed: Vec<String> = plans
            .iter()
            .filter(|(_, url, _, _, _)| {
                password_free_conninfo(url).is_some_and(|c| endpoint_can_come_from_elsewhere(&c))
            })
            .map(|(label, _, _, _, _)| (*label).clone())
            .collect();
        addressed.sort();
        if !addressed.is_empty() {
            return Err(ScrubError::UnprintableHostaddrTarget { targets: addressed });
        }
        // Refuse a target naming more than one endpoint. Sizing and pasting connect separately
        // and can reach different members, so the printed `LIMIT` can be wrong, and `LIMIT 0`
        // empties the root instead of sampling it.
        let mut multi: Vec<String> = plans
            .iter()
            .filter(|(_, url, _, _, _)| {
                password_free_conninfo(url).is_some_and(|c| states_multiple_endpoints(&c))
            })
            .map(|(label, _, _, _, _)| (*label).clone())
            .collect();
        multi.sort();
        if !multi.is_empty() {
            return Err(ScrubError::UnprintableMultiHostTarget { targets: multi });
        }
        // Refuse if any target rewrites an `#[encrypted]` column. That rewrite is sealed per row
        // in Rust and has no SQL form, so the script would sample and empty as advertised while
        // every kept row keeps its production ciphertext. An in-script `RAISE EXCEPTION` does
        // not help: the printed `COMMIT` turns the abort into a ROLLBACK and psql runs the lines
        // after it (the `VACUUM`s, the next target's block), and `\quit` hands the rest of the
        // paste to the shell. The plan is still reported; only the script is withheld.
        let mut encrypted_rewrites: Vec<String> = plans
            .iter()
            .flat_map(|(label, _, plan, _, _)| {
                plan.tables.iter().flat_map(move |table| {
                    table
                        .encrypted
                        .iter()
                        .map(move |rewrite| format!("{label}: {}.{}", table.table, rewrite.column))
                })
            })
            .collect();
        encrypted_rewrites.sort();
        if !encrypted_rewrites.is_empty() {
            return Err(ScrubError::UnprintableEncryptedRewrite {
                columns: encrypted_rewrites,
            });
        }
        // Printed in the order `execute` runs them: purges, the sample, then the rewrites, with
        // the purges the plan defers held until after the sample. A deferred purge printed
        // early would be SQL that fails when run.
        //
        // BEGIN/COMMIT is required: `execute` runs all of this in one transaction, and the
        // sample's `ON COMMIT DROP` keep-sets would be dropped before use under autocommit.
        //
        // Size every sampled target before printing a line. Sizing connects and reads live
        // counts, so a failure on a later target would otherwise land after an earlier
        // target's complete block, `COMMIT` included, and running that output would scrub
        // only part of the topology.
        let mut sized: Vec<Option<BTreeMap<String, i64>>> = Vec::with_capacity(plans.len());
        for (label, url, _, _, sampling) in &plans {
            sized.push(match sampling {
                Some(plan) => {
                    let mut conn = probe_connection(url, label, "size the sample")?;
                    Some(
                        sample::source_counts(&mut conn, plan)
                            .map_err(|e| ScrubError::Sql(e.to_string()))?,
                    )
                }
                None => None,
            });
        }
        // A non-interactive run already stops on a failed `\connect`; this stops it on every
        // other error too. psql ignores it in an interactive paste, hence the per-target guard.
        eprintln!("  \\set ON_ERROR_STOP on");
        // One flag for the whole stream: everything so far succeeded on the target it named.
        // `execute` stops at the first failing target, so the script must too. A skipped block
        // never reaches the `\gset` that sets the flag again, so one failure skips every later
        // target.
        eprintln!("  \\set autumn_ok true");
        for (index, (label, url, plan, facts, sampling)) in plans.iter().enumerate() {
            let no_deferral = BTreeSet::new();
            let deferred: &BTreeSet<String> =
                sampling.as_ref().map_or(&no_deferral, |s| &s.purge_after);
            let purges = purge_statements(&facts.framework_tables, &sources.config);
            let phases = emptying_phases(&purges, deferred, sampling.as_ref());
            // Each target is a different database in one printed stream, so each block opens
            // with its own `\connect`. The whole block, `\connect` included, is gated so an
            // earlier rollback stops it.
            eprintln!("  \\if :autumn_ok");
            for line in psql_connect(label, url) {
                eprintln!("  {line}");
            }
            // Prove the reconnect landed where it was aimed, from psql's own view of the
            // connection. See `psql_connection_assertion`.
            if let Some(conninfo) = password_free_conninfo(url) {
                for line in psql_connection_assertion(&conninfo, &facts.endpoint.database) {
                    eprintln!("  {line}");
                }
            }
            // Reset per target. `\gset` leaves a variable untouched when its query fails, so
            // this `false` is what survives an aborted transaction.
            eprintln!("  \\set autumn_scrubbed false");
            eprintln!("  BEGIN;");
            // The session pins `execute` sets, before anything reads or writes: otherwise a
            // role-level `search_path` resolves the generated calls elsewhere. `SET LOCAL`
            // writes nothing, so nothing destructive precedes the guard.
            for statement in session_settings() {
                eprintln!("  {statement};");
            }
            // Asserted again: the pasting session brings its own replication role. See
            // `replication_role_assertion`.
            eprintln!("  {}", replication_role_assertion());
            // Inside the transaction and before every destructive statement, so a `\connect`
            // that silently failed aborts this block instead of running it on the previous target.
            eprintln!("  {}", target_guard(&facts.endpoint));
            // The locks `execute` takes: without them a concurrent insert can land after the
            // DELETE meant to remove it.
            for statement in lock_statements(plan, &purges, sampling.as_ref()) {
                eprintln!("  {statement};");
            }
            for (_, statement) in &phases.before {
                eprintln!("  {statement};");
            }
            if let Some(sampling) = sampling {
                report_sample_sql(sampling, sized[index].as_ref());
            }
            for (_, statement) in &phases.after_sample {
                eprintln!("  {statement};");
            }
            // No `table.encrypted` arm here: a plan with any encrypted rewrite
            // is refused above, before a line of this script is printed.
            for table in &plan.tables {
                if let Some(sql) = &table.sql {
                    eprintln!("  {sql};");
                }
            }
            // Last, as in `execute`, so "emptied" holds even if a rewrite trigger re-filled one.
            for (_, statement) in &phases.final_pass {
                eprintln!("  {statement};");
            }
            // A materialized view keeps its own copy of the pre-scrub rows, so refresh each, in
            // dependency order, inside the transaction as `execute` does: a refresh the role may
            // not run then rolls the rewrites back.
            for view in &facts.materialized_views {
                eprintln!("  REFRESH MATERIALIZED VIEW {};", qualified_ident(view));
            }
            // The closing pass `execute` runs: a view unpopulated when probed ends unpopulated.
            for view in &facts.unpopulated_views {
                eprintln!(
                    "  REFRESH MATERIALIZED VIEW {} WITH NO DATA;",
                    qualified_ident(view)
                );
            }
            // The emptiness proof, after every write including the refreshes: a trigger or a
            // view's function can refill an emptied table. `execute` checks here and rolls back.
            for (table, _) in &phases.final_pass {
                eprintln!("  {};", emptiness_assertion(table));
            }
            // The sample's postconditions, where `verify_sample_survived_refreshes` runs and for
            // the same reason. See `sample_postcondition_statements`.
            if let Some(sampling) = sampling {
                for (statement, comment) in sample_postcondition_statements(sampling) {
                    eprintln!("  {statement}; -- {comment}");
                }
            }
            // Last in the transaction: an aborted transaction refuses it, so `\gset` assigns
            // nothing and `autumn_scrubbed` stays false.
            eprintln!("  SELECT true AS autumn_scrubbed \\gset");
            eprintln!("  COMMIT;");
            // Emitted for every target, sampled or not: the fence records whether it scrubbed
            // and carries a failure forward.
            for line in post_commit_fence(&facts.endpoint) {
                eprintln!("  {line}");
            }
            // Closes the `\if :autumn_ok` the connection assertion opened, then
            // the one this target opened.
            eprintln!("  \\endif");
            eprintln!("  \\endif");
        }
        // Compaction follows every target's transaction, as in the executor: a failed VACUUM
        // between two blocks would stop the script under `ON_ERROR_STOP` and leave later
        // targets unscrubbed. Gated as a whole on `:autumn_ok`, since the executor compacts
        // nothing once any `execute` fails.
        let sampled: Vec<_> = plans
            .iter()
            .filter_map(|(label, url, _, facts, sampling)| {
                sampling.as_ref().map(|s| (label, url, facts, s))
            })
            .collect();
        if !sampled.is_empty() {
            eprintln!("  \\if :autumn_ok");
            // Warning-only from here, as in the executor, so one failed VACUUM does not skip
            // the rest. Nothing below rewrites rows, and a failed `\connect` still hits the
            // per-target guard.
            eprintln!("  \\set ON_ERROR_STOP off");
            for (label, url, facts, sampling) in sampled {
                let purges = purge_statements(&facts.framework_tables, &sources.config);
                for line in psql_connect(label, url) {
                    eprintln!("  {line}");
                }
                // False first, so a failing `\gset` cannot carry the previous target's answer
                // forward. The full psql proof, not just the endpoint: this is a second
                // `\connect`, and a `VACUUM (FULL)` on the wrong target locks and rewrites
                // every table it names.
                eprintln!("  \\set autumn_here false");
                eprintln!(
                    "  SELECT ({} AND NOT ({})) AS autumn_here \\gset",
                    password_free_conninfo(url).map_or_else(
                        || "false".to_owned(),
                        |conninfo| psql_connection_terms(&conninfo, &facts.endpoint.database),
                    ),
                    endpoint_mismatch(&facts.endpoint)
                );
                eprintln!("  \\if :autumn_here");
                eprintln!("  SET lock_timeout = '{COMPACT_LOCK_TIMEOUT}';");
                for table in compacted_tables(sampling, &purged_tables(&purges)) {
                    eprintln!("  VACUUM (FULL, ANALYZE) {};", qualified_ident(table));
                }
                eprintln!("  \\endif");
            }
            eprintln!("  \\endif");
        }
        eprintln!("\n\u{2713} Dry run only \u{2014} nothing was written.");
        return Ok(());
    }

    // Resolve the key before anything is written, so a missing key is a refusal rather than a
    // half-scrubbed database.
    if plans
        .iter()
        .any(|(_, _, plan, _, _)| plan.tables.iter().any(|t| !t.encrypted.is_empty()))
    {
        let ring = resolve_key_ring(profile, Path::new("."))?;
        autumn_web::encryption::install_key_ring(ring);
    }

    // ── Pass 2: apply ───────────────────────────────────────────────────────
    //
    // Every failure from here on says which databases are already scrubbed and which still
    // hold real data.
    let mut committed: Vec<&str> = Vec::new();
    let warn_committed = |committed: &[&str]| {
        if !committed.is_empty() {
            eprintln!(
                "\n\u{26A0}\u{FE0F}  Already committed before this failure: {}. \
                 Those databases ARE scrubbed; every later target is untouched and still \
                 holds real data.",
                committed.join(", ")
            );
        }
    };
    // The materialized views ride along for the size report; compaction skips them because
    // `REFRESH` already rewrote each heap.
    let mut pending_compaction: Vec<PendingCompaction<'_>> = Vec::new();
    for (label, url, plan, facts, sampling) in &plans {
        let purges = purge_statements(&facts.framework_tables, &sources.config);
        let (applied, sampled) = execute(
            url,
            plan,
            &purges,
            &ViewRefresh {
                ordered: &facts.materialized_views,
                all: &facts.all_materialized_views,
                unpopulated: &facts.unpopulated_views,
            },
            sampling.as_ref(),
            facts,
            label,
        )
        .inspect_err(|_| warn_committed(&committed))?;
        // This target is committed from here on, so a later failure must say so.
        committed.push(label);
        for (table, rows) in applied {
            eprintln!("  \u{2713} {table}: {rows} row(s) scrubbed.");
        }
        if let (Some(sampling), Some(sampled)) = (sampling.as_ref(), sampled) {
            report_sample_outcome(label, &sampled);
            pending_compaction.push((
                url.as_str(),
                label.as_str(),
                sampling,
                purged_tables(&purges),
                facts.all_materialized_views.clone(),
                sampled.size_before,
            ));
        }
    }

    // The artifact is captured before compaction. Locks are released at commit, so a
    // concurrent write can land unscrubbed rows before the dump; a long `VACUUM FULL` first
    // would widen that window. `pg_dump` is logical, so compaction does not change the dump.
    if let Some(dir) = &args.output {
        eprintln!("\u{2500}\u{2500} writing a scrubbed artifact \u{2500}\u{2500}");
        super::backup::backup(&super::backup::BackupArgs {
            profile: args.profile.clone(),
            dir: Some(dir.clone()),
            format: super::backup::BackupFormat::Custom,
            keep: None,
            target: super::backup::TargetSelector::All,
            upload: false,
        })?;
    }

    // Deleting rows does not shrink the table files, so the sample is compacted here. VACUUM
    // FULL cannot run inside a transaction, so this follows the commit.
    for (url, label, sampling, purged, refreshed, size_before) in pending_compaction {
        report_reclaimed_size(url, label, sampling, &purged, &refreshed, size_before);
    }

    eprintln!("\n\u{2713} Scrub complete.");
    Ok(())
}

/// Resolve the `--sample` subset for one target from the same schema snapshot
/// the column classification used.
fn build_sample_plan_for(
    args: &ScrubArgs,
    sources: &SourceClassification,
    tables: &[Table],
    facts: &DatabaseFacts,
) -> Result<sample::SamplePlan, ScrubError> {
    // A partition's rows are addressed through its parent; planning it too would count and
    // delete them twice. `build_plan` skips it for the same reason.
    let universe: Vec<(String, Vec<String>)> = tables
        .iter()
        .filter(|t| !facts.partitions.contains_key(&t.name))
        .map(|t| (t.name.clone(), t.primary_key.clone()))
        .collect();
    let framework: BTreeSet<String> = facts.framework_tables.iter().cloned().collect();
    let purged: BTreeSet<String> = purge_statements(&facts.framework_tables, &sources.config)
        .into_iter()
        .map(|(table, _)| table)
        .collect();
    Ok(sample::build_plan(&sample::SampleInputs {
        roots: &sources.roots,
        seed: args.seed,
        rules: &sources.config.sample,
        tables: &universe,
        foreign_keys: &facts.foreign_keys,
        framework_tables: &framework,
        purged: &purged,
        partitions: &facts.partitions,
    })?)
}

#[cfg(test)]
mod tests;
