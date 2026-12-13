//! Framework tables that a scrub empties.

use std::collections::BTreeSet;

use super::config::{FRAMEWORK_PAYLOAD_TABLES, ScrubConfig};
use super::replace::qualified_ident;
use super::{SCRUB_CONFIG_FILE, sample};

/// The framework-owned table names worth probing for: the built-in payload
/// carriers plus every `[framework] purge` entry.
pub(super) fn probe_table_names(config: &ScrubConfig) -> BTreeSet<String> {
    FRAMEWORK_PAYLOAD_TABLES
        .iter()
        .map(|t| (*t).to_owned())
        .chain(config.framework.purge.iter().cloned())
        .collect()
}

/// Tell the operator about framework-owned payload tables the classification
/// never sees: which ones will be emptied, and which ones are being left alone.
pub(super) fn report_framework_tables(present: &[String], config: &ScrubConfig) {
    if present.is_empty() {
        return;
    }
    let (purged, kept): (Vec<&String>, Vec<&String>) = present
        .iter()
        .partition(|t| config.framework.purge.contains(t));
    for table in purged {
        eprintln!("    {table} \u{2192} emptied (framework, [framework] purge)");
    }
    // Only the built-in payload carriers are warned about: an app that named
    // some other framework table in `purge` has already decided about it.
    let kept: Vec<&&String> = kept
        .iter()
        .filter(|t| FRAMEWORK_PAYLOAD_TABLES.contains(&t.as_str()))
        .collect();
    if kept.is_empty() {
        return;
    }
    eprintln!(
        "  \u{26A0}\u{FE0F}  {} framework-owned table(s) are NOT scrubbed and may carry app-supplied \
         payloads (queued jobs, offline-sync rows, experiment assignments):\n{}\n    \
         Add them to `[framework] purge = [...]` in {SCRUB_CONFIG_FILE} to empty them, or \
         empty them yourself.",
        kept.len(),
        kept.iter()
            .map(|t| format!("      - {t}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
}

/// The `DELETE FROM` statements for the opted-in framework tables that exist.
/// The three emptying passes, in the order `execute` runs them.
///
/// `execute` and `--dry-run` both read this, because they drifted apart twice:
/// the dry run kept printing a purge order the executor no longer used, and then
/// missed the final pass entirely. One definition means the printed SQL is the
/// executed SQL by construction rather than by review.
///
/// - **before** — purges that are safe first, so the sample's deletes can remove
///   the rows they point at;
/// - **`after_sample`** — purges the sample's own emptied rows reference, which
///   have to wait for it;
/// - **`final_pass`** — every purge again, plus the `never_include` tables, run
///   after all writes. This is the pass that makes "emptied" true: a trigger on
///   a scrubbed table can insert the original PII into either kind of table
///   while the rewrites run.
pub(super) fn emptying_phases<'a>(
    purges: &'a [(String, String)],
    deferred: &BTreeSet<String>,
    sampling: Option<&'a sample::SamplePlan>,
) -> EmptyingPhases<'a> {
    let owned = |t: &'a (String, String)| (t.0.as_str(), t.1.clone());
    let mut final_pass: Vec<(&str, String)> = purges.iter().map(owned).collect();
    final_pass.extend(
        sampling
            .map(sample::SamplePlan::emptied_tables)
            .unwrap_or_default(),
    );
    EmptyingPhases {
        before: purges
            .iter()
            .filter(|(t, _)| !deferred.contains(t))
            .map(owned)
            .collect(),
        after_sample: purges
            .iter()
            .filter(|(t, _)| deferred.contains(t))
            .map(owned)
            .collect(),
        final_pass,
    }
}

/// The tables `[framework] purge` empties, as owned names.
///
/// They sit outside the classified universe the sample plans over, so every
/// place that reasons about "what this run empties" has to add them back.
pub(super) fn purged_tables(purges: &[(String, String)]) -> Vec<String> {
    purges.iter().map(|(table, _)| table.clone()).collect()
}

/// One target's deferred compaction: its URL and label, the sample plan, the
/// `[framework] purge` targets, the materialized views the run refreshed, and
/// the size measured before any of it ran.
///
/// Compaction can only happen after the commit — `VACUUM FULL` cannot join a
/// transaction — so every target's inputs are carried out of the loop that
/// scrubbed it.
pub(super) type PendingCompaction<'a> = (
    &'a str,
    &'a str,
    &'a sample::SamplePlan,
    Vec<String>,
    Vec<String>,
    i64,
);

/// Every relation the size report measures beside the sample's own tables.
///
/// The `[framework] purge` targets, because `DELETE` frees no file space so an
/// emptied buffer keeps its whole file until compaction rewrites it — and the
/// materialized views the run refreshes, because a view is rebuilt from
/// whatever survives the sample and one over reference data does not shrink at
/// all. Both sides of the ratio use this same set, or the ratio compares
/// different things.
pub(super) fn also_measured(purged: &[String], refreshed: &[String]) -> Vec<String> {
    let mut names: Vec<String> = purged.iter().chain(refreshed).cloned().collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// Every table the run rewrites with `VACUUM (FULL, ANALYZE)` after the commit.
///
/// Deleting rows frees no file space, so a table this run emptied still costs
/// the source's disk until it is rewritten — and the size report is measured
/// over this same set, so a table missing here is one the run reports as
/// reclaimed while its file is untouched. `[framework] purge` targets belong in
/// it for exactly that reason: an emptied offline-sync buffer is often the
/// largest thing the run removes.
///
/// Shared with the dry run, so the printed compaction is the executed one.
pub(super) fn compacted_tables<'a>(
    plan: &'a sample::SamplePlan,
    purged: &'a [String],
) -> Vec<&'a str> {
    let mut tables: Vec<&str> = plan
        .subsetted_tables()
        .into_iter()
        .chain(purged.iter().map(String::as_str))
        .collect();
    tables.sort_unstable();
    tables.dedup();
    tables
}

/// The emptying passes `emptying_phases` returns, as `(table, statement)`.
pub(super) struct EmptyingPhases<'a> {
    pub(super) before: Vec<(&'a str, String)>,
    pub(super) after_sample: Vec<(&'a str, String)>,
    pub(super) final_pass: Vec<(&'a str, String)>,
}

pub(super) fn purge_statements(present: &[String], config: &ScrubConfig) -> Vec<(String, String)> {
    present
        .iter()
        .filter(|t| config.framework.purge.contains(t))
        .map(|t| (t.clone(), format!("DELETE FROM {}", qualified_ident(t))))
        .collect()
}
