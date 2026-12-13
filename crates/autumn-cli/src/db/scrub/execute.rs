//! Apply the scrub plan to a Postgres target.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use diesel::connection::SimpleConnection as _;
use diesel::{Connection as _, PgConnection, RunQueryDsl as _, sql_query};

use crate::db::{quote_ident, quote_literal};

use super::classify::{EncryptedRewrite, ScrubPlan};
use super::config::Strategy;
use super::error::ScrubError;
use super::facts::{DatabaseFacts, RowCount, live_schema_drift, probe_connection};
use super::purge::{also_measured, emptying_phases, purged_tables};
use super::replace::qualified_ident;
use super::script::{lock_statements, session_settings};
use super::{SCRUB_EMAIL_DOMAIN, sample};

/// Resolve the target's attribute-encryption key ring from the project's
/// credentials for `profile`.
///
/// Refused rather than skipped when the plan needs one: writing a plain string
/// into an `#[encrypted]` column would make every later repository read of that
/// row fail as malformed ciphertext, so a missing key is a hard stop, not a
/// silent downgrade.
pub(super) fn resolve_key_ring(
    profile: &str,
    project_root: &Path,
) -> Result<autumn_web::encryption::KeyRing, ScrubError> {
    let store = autumn_web::credentials::load_credentials(profile, project_root).map_err(|e| {
        ScrubError::EncryptionKeyUnavailable {
            profile: profile.to_owned(),
            detail: e.to_string(),
        }
    })?;
    match autumn_web::encryption::key_ring_from_credentials(&store) {
        Ok(Some(ring)) => Ok(ring),
        Ok(None) => Err(ScrubError::EncryptionKeyUnavailable {
            profile: profile.to_owned(),
            detail: format!(
                "`{}.primary_key` is not configured",
                autumn_web::encryption::CREDENTIALS_NAMESPACE
            ),
        }),
        Err(e) => Err(ScrubError::EncryptionKeyUnavailable {
            profile: profile.to_owned(),
            detail: e.to_string(),
        }),
    }
}

/// How many rows of encrypted replacements are shipped back per statement.
pub(super) const ENCRYPTED_BATCH_ROWS: usize = 500;

/// One row's encrypted replacement.
#[derive(diesel::QueryableByName)]
pub(super) struct RowTokenRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    pub(super) row_key: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    pub(super) token: String,
}

/// Rewrite one `#[encrypted]` column, row by row, with a valid AEAD envelope of
/// a fake plaintext produced under the target's own key.
///
/// This is the one rewrite that cannot be a SQL expression: the envelope is
/// `base64(header ‖ nonce ‖ ciphertext)` built by [`autumn_web::encryption`], so
/// the rows are read, encrypted in Rust, and shipped back in batched
/// `UPDATE … FROM (VALUES …)` statements. Rows whose value is already `NULL` are
/// left alone, exactly as the SQL path's `CASE` does.
pub(super) fn rewrite_encrypted_column(
    conn: &mut PgConnection,
    table: &str,
    row_key: &str,
    rewrite: &EncryptedRewrite,
) -> Result<usize, diesel::result::Error> {
    use autumn_web::encryption::{Mode, encrypt_text};

    let ident = quote_ident(&rewrite.column);
    let seed = format!("{} || '|' || ({row_key})", quote_literal(&rewrite.column));
    let rows: Vec<RowTokenRow> = sql_query(format!(
        "SELECT ({row_key}) AS row_key, md5({seed}) || md5(({seed}) || '#2') AS token \
         FROM {} WHERE {ident} IS NOT NULL",
        qualified_ident(table),
    ))
    .load(conn)?;

    let mode = if rewrite.deterministic {
        Mode::Deterministic
    } else {
        Mode::Randomized
    };
    let mut updated = 0;
    for chunk in rows.chunks(ENCRYPTED_BATCH_ROWS) {
        let mut values = Vec::with_capacity(chunk.len());
        for row in chunk {
            let plaintext = encrypted_plaintext(rewrite.shape, &row.token);
            // A key ring is installed before the apply pass, so this fails only on a broken key.
            // It is mapped to a SQL error so the transaction rolls back.
            let envelope = encrypt_text(mode, &plaintext).map_err(|e| {
                diesel::result::Error::QueryBuilderError(
                    format!(
                        "could not encrypt a replacement for {table}.{}: {e}",
                        rewrite.column
                    )
                    .into(),
                )
            })?;
            values.push(format!(
                "({}, {})",
                quote_literal(&row.row_key),
                quote_literal(&envelope)
            ));
        }
        updated += sql_query(format!(
            "UPDATE {} AS t SET {ident} = v.val FROM (VALUES {}) AS v(k, val) \
             WHERE ({row_key}) = v.k",
            qualified_ident(table),
            values.join(", ")
        ))
        .execute(conn)?;
    }
    Ok(updated)
}

/// The plaintext sealed into an `#[encrypted]` column for one row.
pub(super) fn encrypted_plaintext(shape: Strategy, token: &str) -> String {
    match shape {
        Strategy::Email => format!("scrubbed+{token}{SCRUB_EMAIL_DOMAIN}"),
        _ => format!("[scrubbed:{token}]"),
    }
}

/// Characters of the stored base64 envelope for [`encrypted_plaintext`]: a
/// 20-byte header, the plaintext, and a 16-byte AEAD tag. The token is two
/// `md5` hex digests, 64 characters.
pub(super) fn envelope_len(shape: Strategy) -> usize {
    const HEADER_AND_TAG: usize = 20 + 16;
    const TOKEN: usize = 64;
    let plaintext = encrypted_plaintext(shape, &"0".repeat(TOKEN)).len();
    (HEADER_AND_TAG + plaintext).div_ceil(3) * 4
}

/// What one database's scrub wrote: `(table, rows)` per rewrite, plus the
/// sample's own outcome when `--sample` was given.
pub(super) type Applied = (Vec<(String, usize)>, Option<sample::SampleOutcome>);

/// The materialized-view work one target's transaction owes: which views to
/// refresh and in what order, the flat closure the size report measures over,
/// and every view to leave `WITH NO DATA` once those refreshes are done.
pub(super) struct ViewRefresh<'a> {
    pub(super) ordered: &'a [String],
    pub(super) all: &'a [String],
    pub(super) unpopulated: &'a [String],
}

/// Re-check the sample's postconditions after every materialized view refresh.
///
/// `sample::apply` selects the subset, deletes, verifies the foreign keys and
/// counts — all BEFORE the refreshes, which are the last writes in the
/// transaction and can perform DML of their own. Measured, a tracked `BEGIN
/// ATOMIC` function writing into `comments` left the run reporting
/// `comments: 403 -> 4 row(s)` and `Scrub complete` over a table holding 7 rows,
/// 3 of them never rewritten: the subset was not the subset, and the reported
/// number was not the number.
///
/// A refresh can also UPDATE, which moves no count. Re-running the foreign-key
/// checks catches the part of that which breaks the subset's integrity; an
/// in-place edit that keeps every reference valid is not something this run can
/// see, and is not claimed to be.
pub(super) fn verify_sample_survived_refreshes(
    conn: &mut PgConnection,
    settled: &sample::SampleOutcome,
    plan: &sample::SamplePlan,
) -> Result<(), sample::SampleFailure> {
    let mut moved = Vec::new();
    for count in &settled.counts {
        let now: RowCount = sql_query(format!(
            "SELECT count(*) AS n FROM {}",
            qualified_ident(&count.table)
        ))
        .get_result(conn)?;
        if now.n != count.after {
            moved.push(format!(
                "{} ({} row(s), sampled to {})",
                count.table, now.n, count.after
            ));
        }
    }
    if !moved.is_empty() {
        moved.sort();
        return Err(sample::SampleFailure::Refused(
            sample::SampleError::SampleMutatedByRefresh { tables: moved },
        ));
    }
    let mut violations = Vec::new();
    for (label, sql) in &plan.integrity_statements() {
        let orphans: RowCount = sql_query(sql).get_result(conn)?;
        if orphans.n > 0 {
            violations.push(format!("{label}: {} unresolved reference(s)", orphans.n));
        }
    }
    if !violations.is_empty() {
        violations.sort();
        return Err(sample::SampleFailure::Refused(
            sample::SampleError::IntegrityViolation { violations },
        ));
    }
    Ok(())
}

/// Run every statement for one database inside a single transaction, so a
/// failure can never leave a half-scrubbed database behind.
// One transaction, in write order; splitting it would hide that order.
#[allow(clippy::too_many_lines)]
pub(super) fn execute(
    url: &str,
    plan: &ScrubPlan,
    purges: &[(String, String)],
    views: &ViewRefresh<'_>,
    sampling: Option<&sample::SamplePlan>,
    facts: &DatabaseFacts,
    label: &str,
) -> Result<Applied, ScrubError> {
    if plan.tables.is_empty() && purges.is_empty() && views.ordered.is_empty() && sampling.is_none()
    {
        return Ok((Vec::new(), None));
    }
    let mut conn = probe_connection(url, label, "apply the scrub")?;
    let mut counts = Vec::with_capacity(plan.tables.len());
    let mut outcome = None;
    let mut drift: Vec<String> = Vec::new();
    // The transaction's error type carries BOTH channels, so a sample refusal
    // rolls back as itself rather than as an opaque database error.
    conn.transaction::<_, sample::SampleFailure, _>(|conn| {
        // Pin name resolution and string-literal meaning: a role- or database-level `search_path`
        // could redirect a write to an unclassified table, and `quote_literal`'s doubled quotes
        // change meaning under `standard_conforming_strings = off`.
        conn.batch_execute(&session_settings().join("; "))?;
        // Lock every table the transaction writes or empties: the plan came from another
        // connection's snapshot, and a row inserted in between would survive the scrub.
        // SHARE ROW EXCLUSIVE blocks writers but allows plain reads.
        for statement in lock_statements(plan, purges, sampling) {
            sql_query(statement).execute(conn)?;
        }
        // The locks above wait for a concurrent migration to commit, then see
        // its schema. Compare against the snapshot the plan was built from, so
        // a column added in that window cannot commit unclassified.
        drift = live_schema_drift(conn, facts)?;
        if !drift.is_empty() {
            return Err(sample::SampleFailure::Db(
                diesel::result::Error::RollbackTransaction,
            ));
        }
        // Purges run first so a framework table referencing a sampled one is empty before the
        // sample deletes its parents; deferred purges are the reverse case and wait for the
        // sample. These passes only make the deletes possible: the final pass after the rewrites
        // is what guarantees emptiness. Rows removed are summed across passes.
        let no_deferral = BTreeSet::new();
        let deferred: &BTreeSet<String> = sampling.map_or(&no_deferral, |s| &s.purge_after);
        let phases = emptying_phases(purges, deferred, sampling);
        let mut purged_rows: BTreeMap<&str, usize> = BTreeMap::new();
        for (table, statement) in &phases.before {
            let rows = sql_query(statement).execute(conn)?;
            *purged_rows.entry(*table).or_default() += rows;
        }
        // Then the subset, so the rewrites below touch only the rows that
        // survive it — and so no combination of flags can commit a row that was
        // sampled but not scrubbed: both happen in this one transaction.
        if let Some(sampling) = sampling {
            outcome = Some(sample::apply(
                conn,
                sampling,
                // The uncapped list: refresh order comes from the walk, but a view its depth cap
                // dropped still holds its heap, so the size report must measure it too.
                &also_measured(&purged_tables(purges), views.all),
            )?);
        }
        // The deferred purges, now that the sample has emptied what referenced
        // them. Empty unless a plan deferred one, so an unsampled scrub still
        // runs every purge in the single pass above.
        for (table, statement) in &phases.after_sample {
            let rows = sql_query(statement).execute(conn)?;
            *purged_rows.entry(*table).or_default() += rows;
        }
        for table in &plan.tables {
            if let Some(sql) = &table.sql {
                let rows = sql_query(sql).execute(conn)?;
                counts.push((table.table.clone(), rows));
            }
            for rewrite in &table.encrypted {
                let rows = rewrite_encrypted_column(conn, &table.table, &table.row_key, rewrite)?;
                counts.push((format!("{}.{}", table.table, rewrite.column), rows));
            }
        }
        // The authoritative pass, after every rewrite: every purge again plus the `never_include`
        // tables. An `UPDATE` trigger on a scrubbed table, or a `DELETE` trigger fired by the
        // sample, can copy `OLD` PII into either kind.
        for (table, statement) in &phases.final_pass {
            let rows = sql_query(statement).execute(conn)?;
            *purged_rows.entry(*table).or_default() += rows;
        }
        for (table, rows) in purged_rows {
            counts.push((format!("{table} (emptied)"), rows));
        }

        // Inside the transaction, so a refresh the role may not run rolls the rewrites back
        // instead of committing base tables a stale materialized view contradicts.
        for view in views.ordered {
            sql_query(format!(
                "REFRESH MATERIALIZED VIEW {}",
                qualified_ident(view)
            ))
            .execute(conn)?;
            counts.push((format!("{view} (materialized view refreshed)"), 0));
        }
        // Then `WITH NO DATA` for every view that was unpopulated when probed: those populated
        // only to rebuild a dependent, and those skipped, which a concurrent session could have
        // filled from pre-scrub rows. Last, because emptying a source before its dependent is
        // refreshed makes that refresh fail.
        for view in views.unpopulated {
            sql_query(format!(
                "REFRESH MATERIALIZED VIEW {} WITH NO DATA",
                qualified_ident(view)
            ))
            .execute(conn)?;
            counts.push((format!("{view} (materialized view left unpopulated)"), 0));
        }

        // Prove the promise instead of ordering for it, after the refreshes, the last writes. A
        // trigger fired by the emptying pass can refill a table emptied earlier (the trigger
        // graph can be cyclic), and a refresh can run a function that INSERTs; volatility does
        // not rule that out, since `STABLE BEGIN ATOMIC INSERT ...` is accepted.
        let mut refilled = Vec::new();
        for (table, _) in &phases.final_pass {
            let row: RowCount = sql_query(format!(
                "SELECT count(*) AS n FROM {}",
                qualified_ident(table)
            ))
            .get_result(conn)?;
            if row.n > 0 {
                refilled.push(format!("{table} ({} row(s))", row.n));
            }
        }
        if !refilled.is_empty() {
            refilled.sort();
            refilled.dedup();
            return Err(sample::SampleFailure::Refused(
                sample::SampleError::NotEmptied { tables: refilled },
            ));
        }

        // `sample::apply` checked its postconditions before the refreshes, which can write, so
        // they are checked again. See `verify_sample_survived_refreshes`.
        if let (Some(settled), Some(plan)) = (outcome.as_ref(), sampling) {
            verify_sample_survived_refreshes(conn, settled, plan)?;
        }
        // Again, as the last check before commit: a table the plan does not
        // lock can change after the first comparison.
        drift = live_schema_drift(conn, facts)?;
        if !drift.is_empty() {
            return Err(sample::SampleFailure::Db(
                diesel::result::Error::RollbackTransaction,
            ));
        }
        Ok(())
    })
    .map_err(|e| match e {
        _ if !drift.is_empty() => ScrubError::SchemaChanged {
            entries: std::mem::take(&mut drift),
        },
        sample::SampleFailure::Refused(refusal) => ScrubError::from(refusal),
        sample::SampleFailure::Db(error) => ScrubError::Sql(error.to_string()),
    })?;
    Ok((counts, outcome))
}
