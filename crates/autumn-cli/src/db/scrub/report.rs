//! Reports printed before and after a scrub.

use std::collections::BTreeMap;

use diesel::{RunQueryDsl as _, sql_query};

use super::classify::ScrubPlan;
use super::facts::{DatabaseFacts, probe_connection};
use super::purge::{also_measured, compacted_tables};
use super::replace::qualified_ident;
use super::sample;
use super::script::integrity_assertion;

/// Print what the sample will select, before anything is written.
pub(super) fn report_sample_plan(label: &str, plan: &sample::SamplePlan) {
    let roots: Vec<String> = plan
        .tables
        .iter()
        .filter_map(|t| match t.role {
            sample::SampleRole::Root(amount) => Some(match amount {
                sample::SampleAmount::Percent(pct) => format!("{} {pct}%", t.table),
                sample::SampleAmount::Count(n) => format!("{} {n} row(s)", t.table),
            }),
            _ => None,
        })
        .collect();
    eprintln!(
        "  \u{2139} Sampling {label} from {}, seed {} \u{2014} the same seed against the same \
         source selects the identical rows.",
        roots.join(", "),
        plan.seed,
    );
}

/// Print the statements a sample would run, for `--dry-run`.
///
/// The selection walk repeats until it stops finding related rows, so its
/// statements are shown once with that noted rather than unrolled: how many
/// passes a schema needs is a property of the data, not of the plan.
pub(super) fn report_sample_sql(plan: &sample::SamplePlan, counts: Option<&BTreeMap<String, i64>>) {
    // Live counts read outside the scrub's transaction: a concurrent write can move one
    // before the script runs, as with any dry run against a live database.
    let empty = BTreeMap::new();
    let counts = counts.unwrap_or(&empty);
    for statement in plan.setup_statements() {
        eprintln!("  {statement};");
    }
    for statement in plan.seed_statements(counts) {
        eprintln!("  {statement};");
    }
    for statement in plan.index_statements() {
        eprintln!("  {statement};");
    }
    // The walk as a real loop: one pass reaches only as deep as the catalog's edge order
    // allows, and the rows it misses are deleted without breaking any foreign key, so no
    // assertion below would catch it.
    eprintln!("  {};", plan.walk_loop_statement().replace('\n', "\n  "));
    for statement in plan.delete_statements() {
        eprintln!("  {statement};");
    }
    for (constraint, statement) in plan.integrity_statements() {
        eprintln!(
            "  {}; -- verifies {constraint}",
            integrity_assertion(&statement)
        );
    }
    // Captured where the executor takes its `after` counts, at paste time because the
    // subset's size depends on the data. `sample_postcondition_statements` asserts against
    // them after the refreshes.
    for statement in sample_count_capture_statements(plan) {
        eprintln!("  {statement};");
    }
}

/// Statements capturing every sampled table's post-sample row count.
///
/// The printed equivalent of the `after` snapshot in
/// `sample::apply`'s `SettledSampleCounts`: a temporary table (`ON COMMIT
/// DROP`, like the sample's own keep sets) holding `(table_index, n)` for
/// every sampled table, captured exactly where the executor captures its own
/// counts — after the deletes and the integrity checks, before everything
/// that follows in the printed sequence.
///
/// A temp table rather than `\gset` variables: psql does not interpolate
/// variables inside dollar-quoted `DO` blocks, where the assertion below
/// reads them back — and a variable per table would need a `\if`/`\else`
/// pair each, a new idiom for this script. One table, one index, no escaping
/// puzzles: the counts never pass through a string literal.
pub(super) fn sample_count_capture_statements(plan: &sample::SamplePlan) -> Vec<String> {
    if plan.tables.is_empty() {
        return Vec::new();
    }
    let selects = plan
        .tables
        .iter()
        .enumerate()
        .map(|(index, table)| {
            format!(
                "SELECT {index} AS table_index, (SELECT count(*) FROM {}) AS n",
                qualified_ident(&table.table)
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    vec![format!(
        "CREATE TEMPORARY TABLE {SAMPLE_COUNTS_TABLE} ON COMMIT DROP AS {selects}"
    )]
}

/// The temp table the printed sample captures its counts into.
///
/// `pg_temp` is searched first for unqualified relation names, so for the
/// rest of the pasted transaction this table would shadow an application
/// relation of the same name — a rewrite trigger doing an unqualified
/// `INSERT` would write here instead, and the dry run would diverge from the
/// executed path, which creates no such table. The suffix makes a collision
/// implausible, and every read goes through `pg_temp.` explicitly.
pub(super) const SAMPLE_COUNTS_TABLE: &str = "autumn_scrub_sample_counts_7c3e91d4a2";

/// Statements re-proving the sample's postconditions after the refreshes.
///
/// This is the printed half of `verify_sample_survived_refreshes`, which the
/// executed path runs in exactly this position. The dry run advertised the
/// same "exact SQL" without it, so a pasted script committed a subset the
/// real command rolls back: a refresh's query can call a function whose body
/// INSERTs — measured, a tracked `BEGIN ATOMIC` function writing into a
/// `never_include` table left the run reporting `audit_logs: 503 -> 0 row(s)`
/// and `✓ Scrub complete` while three rows carrying real addresses survived.
///
/// The counts are asserted against [`SAMPLE_COUNTS_TABLE`]
/// (`sample_count_capture_statements`): the printer has no live values at
/// print time, and baking the print-time source counts would assert the
/// wrong thing — the subset is what must survive, not the source. The
/// foreign-key half re-runs the same statements `report_sample_sql` prints: a
/// refresh that UPDATEs in place moves no count, and the re-count misses the
/// part of that which breaks the subset's integrity. An in-place edit that
/// keeps every reference valid is not visible here either, and is not claimed
/// to be — the same limit the executor documents.
///
/// Each pair is `(statement, comment)` so the caller can terminate the
/// statement before the `--` comment, the way `integrity_assertion`'s callers
/// do: a `;` after a `--` comment is inside the comment, and the statement
/// would never terminate. The single `DO` block raises once and aborts the
/// transaction, like every other generated assertion here. Table names appear
/// only as quoted identifiers — nothing is escaped into a string literal;
/// the comment carries the `comment_safe`d names for the auditor instead.
/// Same dollar-tag rule as `integrity_assertion`: an identifier may legally
/// contain `$`.
pub(super) fn sample_postcondition_statements(plan: &sample::SamplePlan) -> Vec<(String, String)> {
    if plan.tables.is_empty() {
        return Vec::new();
    }
    let tables = plan
        .tables
        .iter()
        .map(|table| sample::comment_safe(&table.table))
        .collect::<Vec<_>>()
        .join(", ");
    let mismatches = plan
        .tables
        .iter()
        .enumerate()
        .map(|(index, table)| {
            format!(
                "(SELECT count(*) FROM {}) <> \
                 (SELECT n FROM pg_temp.{SAMPLE_COUNTS_TABLE} WHERE table_index = {index})",
                qualified_ident(&table.table)
            )
        })
        .collect::<Vec<_>>()
        .join(" OR ");
    let body = format!(
        "BEGIN IF {mismatches} THEN \
         RAISE EXCEPTION 'a sampled table''s row count moved during the materialized-view refreshes'; \
         END IF; END"
    );
    let tag = sample::dollar_tag(&body);
    let mut statements = vec![(
        format!("DO {tag} {body} {tag}"),
        format!(
            "sampled tables ({tables}): row counts still the sampled subset after the refreshes"
        ),
    )];
    for (constraint, statement) in plan.integrity_statements() {
        statements.push((
            integrity_assertion(&statement),
            format!("re-verifies {constraint} after the refreshes"),
        ));
    }
    statements
}

/// Report what the sample kept, per table and in total (AC #6).
pub(super) fn report_sample_outcome(label: &str, outcome: &sample::SampleOutcome) {
    eprintln!("  \u{2500}\u{2500} {label}: sampled rows \u{2500}\u{2500}");
    for count in &outcome.counts {
        eprintln!(
            "    {}: {} \u{2192} {} row(s) ({}, {})",
            count.table,
            count.before,
            count.after,
            percent_of(count.after, count.before),
            count.role,
        );
    }
    let before: i64 = outcome.counts.iter().map(|c| c.before).sum();
    let after: i64 = outcome.counts.iter().map(|c| c.after).sum();
    eprintln!(
        "    Total: {before} \u{2192} {after} row(s) ({} of the source), settled in {} pass(es).",
        percent_of(after, before),
        outcome.passes,
    );
    eprintln!(
        "  \u{2713} {} foreign key(s) re-verified \u{2014} every reference in the subset resolves.",
        outcome.verified,
    );
}

/// Rewrite every subsetted table so the freed space is really freed, then
/// report the size the sample actually costs.
///
/// This runs AFTER the commit, so the subset is already correct and durable —
/// compaction only decides whether the files match it. A failure here is
/// therefore a warning, not a refusal: the alternative would be to fail a run
/// whose data is already right, and to do it on the one step that waits for an
/// `ACCESS EXCLUSIVE` lock. The wait is bounded for the same reason; an idle
/// connection left open against the target would otherwise block it forever.
pub(super) fn report_reclaimed_size(
    url: &str,
    label: &str,
    plan: &sample::SamplePlan,
    purged: &[String],
    refreshed: &[String],
    before: i64,
) {
    let Ok(mut conn) = probe_connection(url, label, "compact the sampled tables") else {
        warn_not_compacted(before, "could not connect to compact the sampled tables");
        return;
    };
    if let Err(e) = sql_query(format!("SET lock_timeout = '{COMPACT_LOCK_TIMEOUT}'"))
        .execute(&mut conn)
        .map_err(|e| e.to_string())
    {
        warn_not_compacted(before, &e);
        return;
    }
    // A full-copy table has nothing to reclaim, but `data_size` measures it on both sides so
    // the ratio stays comparable.
    for table in compacted_tables(plan, purged) {
        // VACUUM cannot run inside a transaction block.
        if let Err(e) = sql_query(format!("VACUUM (FULL, ANALYZE) {}", qualified_ident(table)))
            .execute(&mut conn)
        {
            warn_not_compacted(before, &format!("{table}: {e}"));
            return;
        }
    }
    // Measured over the same set as `size_before`, refreshed views included: they are not
    // compacted, but leaving them out would understate the result.
    let Ok(after) = sample::data_size(&mut conn, plan, &also_measured(purged, refreshed)) else {
        warn_not_compacted(before, "could not measure the compacted size");
        return;
    };
    eprintln!(
        "    Table size: {} \u{2192} {} ({} of the source).",
        human_bytes(before),
        human_bytes(after),
        percent_of(after, before),
    );
}

/// How long the compaction waits for the exclusive lock it needs.
pub(super) const COMPACT_LOCK_TIMEOUT: &str = "30s";

/// Say that the subset is committed but its files were not rewritten, and how
/// to finish the job by hand.
pub(super) fn warn_not_compacted(before: i64, detail: &str) {
    eprintln!(
        "    \u{26A0}\u{FE0F}  The subset is committed, but the tables were NOT compacted \
         ({detail}).\n    \
         Deleting rows frees no disk on its own, so they still occupy {} \u{2014} close any \
         other connection to this database and run `VACUUM (FULL, ANALYZE)` to reclaim it.",
        human_bytes(before),
    );
}

/// `part` as a percentage of `whole`, one decimal place.
#[allow(clippy::cast_precision_loss)]
pub(super) fn percent_of(part: i64, whole: i64) -> String {
    if whole <= 0 {
        return "n/a".to_owned();
    }
    format!("{:.1}%", part as f64 * 100.0 / whole as f64)
}

/// Bytes at human scale, so "128.0 MB → 3.0 MB" reads at a glance.
#[allow(clippy::cast_precision_loss)]
pub(super) fn human_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut value = bytes.max(0) as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Tables this run writes to that carry a user-defined trigger or rule.
///
/// Covers all three classes of write: the column plan, the `[framework] purge`
/// targets (framework tables are not in `plan.tables`), and the sample.
pub(super) fn triggered_write_targets(
    plan: &ScrubPlan,
    purges: &[(String, String)],
    sampling: Option<&sample::SamplePlan>,
    facts: &DatabaseFacts,
) -> Vec<String> {
    let mut triggered: Vec<String> = plan
        .tables
        .iter()
        .map(|t| t.table.as_str())
        .chain(purges.iter().map(|(table, _)| table.as_str()))
        .chain(
            sampling
                .into_iter()
                .flat_map(sample::SamplePlan::subsetted_tables),
        )
        .filter(|t| facts.triggered_tables.contains(*t))
        .map(str::to_owned)
        .collect();
    triggered.sort_unstable();
    triggered.dedup();
    triggered
}

/// Warn when a table the scrub rewrites carries user-defined triggers.
///
/// An audit/history trigger copies the pre-scrub `OLD` row into another table as
/// the `UPDATE` runs — so a table scrubbed earlier in the same transaction can be
/// re-populated with real values behind the scrub's back.
pub(super) fn report_triggers(
    plan: &ScrubPlan,
    purges: &[(String, String)],
    sampling: Option<&sample::SamplePlan>,
    facts: &DatabaseFacts,
) {
    let triggered = triggered_write_targets(plan, purges, sampling, facts);
    if triggered.is_empty() {
        return;
    }
    eprintln!(
        "  \u{26A0}\u{FE0F}  {} table(s) this run writes to carry user-defined triggers or \
         rules: {}.\n    \
         An audit or history trigger copies the PRE-scrub row into another table as the \
         rewrite or the sample's removals run, which can re-introduce real values; an \
         `ON DELETE ... DO INSTEAD` rule can stop the sample removing anything at all. \
         Check them, or disable them on the copy before scrubbing.",
        triggered.len(),
        triggered.join(", ")
    );
}

/// Print what one database's scrub will do: every column, its strategy, and what
/// classified it — so the operator can audit the decision, not just its effect.
pub(super) fn report_plan(label: &str, plan: &ScrubPlan) {
    eprintln!(
        "\u{2500}\u{2500} {label} \u{2500}\u{2500}\n  {} column(s) across {} table(s) \
         classified as PII.",
        plan.column_count(),
        plan.tables.len()
    );
    for table in &plan.tables {
        for column in &table.columns {
            eprintln!(
                "    {}.{} \u{2192} {} ({})",
                table.table,
                column.column,
                column.strategy.as_str(),
                column.source.as_str()
            );
        }
    }
}

/// The shared prefix of the materialized-view queries: every view in `public`
/// (`mv`), the source-to-dependent edges among them (`edge`), the closure the
/// run has to refresh (`needed`), and those edges restricted to it (`nedge`).
///
/// `edge` is derived rather than read straight out of the catalog, because a
/// materialized view can read another THROUGH an ordinary view and `pg_depend`
/// records only the hop it actually took. Matching a rewrite rule's dependency
/// directly against the set of materialized views drops both hops of `a_report
/// -> bridge_view -> z_source`, leaving two roots that then sort by name.
/// Measured on `PostgreSQL` 16.13: `a_report` refreshed FIRST, from a `z_source`
/// still holding pre-scrub rows, and refreshing `z_source` afterwards does not
/// touch it — `users` scrubbed to 2 rows with 0 original addresses, `z_source`
/// clean, and `a_report` holding all 200, under a reported success. So
/// `rel_edge` takes every rewrite-rule dependency between relations — and the
/// function hops `PostgreSQL` records, `rewrite -> pg_proc -> pg_class`, which a
/// `BEGIN ATOMIC` body produces. `fn_reach` closes that over function-to-function
/// calls first, so a tracked function calling another tracked function is
/// followed the whole way: measured, `a_report -> outer_fn() -> inner_fn() ->
/// z_source` yielded no edge when only the outer function's own relation
/// dependencies were read, and `a_report` refreshed first from a stale
/// `z_source` while keeping all 200 original addresses. `reach` walks that from each
/// materialized view through anything that is not one, and `edge` keeps the
/// pairs that land on one. A function whose body is a string literal records no
/// such dependency at all and cannot be walked; `untraceable_view_functions`
/// refuses those rather than ordering around a gap. `reach` recurses with `UNION` over a
/// finite set of pairs, so it terminates whatever the view graph looks like.
///
/// `fn_seed` is keyed by the RULE, not by the object the rule references,
/// because a rule can name a function by more than one catalog path and the
/// earlier shape could only follow one of them. Measured on `PostgreSQL`
/// 16.13, over the four indirections a rule can record:
///
/// | how the view reaches the function | the rule's `pg_depend` row |
/// | --- | --- |
/// | calls it directly                | `pg_proc` |
/// | through a cast                   | `pg_proc` (the cast function) |
/// | through an aggregate             | `pg_proc` (then `pg_proc -> pg_proc` to the sfunc) |
/// | through a user-defined operator  | `pg_operator` — and NO `pg_proc` row |
/// | through a domain's CHECK         | `pg_type` — and NO `pg_proc` row |
///
/// The first three were already followed; the last two were not, and the
/// operator case is a silent leak rather than a missed refinement. Measured:
/// `a_report` reading `z_source` only through `1 ==> 200`, whose implementation
/// is a tracked `BEGIN ATOMIC` function, produced no edge at all, so the two
/// views sorted by name, `a_report` refreshed FIRST from a stale `z_source`,
/// and the run reported `Scrub complete` with `users` at 2 rows, `z_source`
/// clean, and all 200 original addresses still in `a_report`. The domain case
/// is the same blind spot and fails closed instead — the check fires against
/// the stale view during the rewrite and aborts the transaction — but it is the
/// same missing edge, so it is seeded the same way rather than left to luck.
///
/// `oprcode` and `pg_constraint.contypid` are both older than every server this
/// command supports, so neither needs a `has_catalog_column` probe.
///
/// `needed` is every POPULATED view, plus every view one of those reads, however
/// deep. Both halves matter:
///
/// - A view created — or last refreshed — `WITH NO DATA` holds no rows at all.
///   Measured on `PostgreSQL` 16.13: `REFRESH ... WITH NO DATA` truncates the
///   heap (24 kB to 8 kB on a 200-row view) and selecting from one afterwards
///   raises `materialized view "…" has not been populated`. So it has no
///   pre-scrub copy to rebuild, and refreshing it would run the view's query and
///   materialize a heap the database deliberately does not have — on the
///   expensive query such a view usually guards, time and disk spent inside the
///   scrub's transaction, where exhausting either rolls the whole run back.
/// - An unpopulated view a populated one reads is a different case: `REFRESH`
///   on the dependent fails outright while its source is unpopulated (measured:
///   `materialized view "mv_a" has not been populated`), and an unrefreshed
///   populated view keeps its pre-scrub rows. So the source is refreshed after
///   all — and `unpopulated_views` puts it back after, which is safe because
///   emptying a source does not un-populate the dependent already rebuilt from
///   it (measured: the dependent kept `relispopulated` and all 200 rows).
///
/// `needed` recurses with `UNION`, not `UNION ALL`, so it terminates on its own
/// and needs no depth cap. The ordered walk built on top of it still has one,
/// and the unreachable-view refusal exists to catch what that cap drops.
pub(super) const MV_REFRESH_CLOSURE: &str = "WITH RECURSIVE mv AS ( \
     SELECT rel.oid, rel.relispopulated FROM pg_class rel \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
     WHERE rel.relkind = 'm' \
 ), viewrule AS ( \
     SELECT oid, ev_class FROM pg_rewrite WHERE rulename = '_RETURN' AND ev_type = '1' \
 ), dep_fn AS ( \
     SELECT d.classid, d.objid, d.refobjid AS fn \
     FROM pg_depend d \
     WHERE d.classid IN ('pg_rewrite'::regclass, 'pg_proc'::regclass) \
       AND d.refclassid = 'pg_proc'::regclass \
       AND (d.classid = 'pg_proc'::regclass OR d.objid IN (SELECT oid FROM viewrule)) \
     UNION \
     SELECT d.classid, d.objid, o.oprcode \
     FROM pg_depend d \
     JOIN pg_operator o ON o.oid = d.refobjid \
     WHERE d.classid IN ('pg_rewrite'::regclass, 'pg_proc'::regclass) \
       AND d.refclassid = 'pg_operator'::regclass AND o.oprcode <> 0 \
       AND (d.classid = 'pg_proc'::regclass OR d.objid IN (SELECT oid FROM viewrule)) \
     UNION \
     SELECT d.classid, d.objid, cd.refobjid \
     FROM pg_depend d \
     JOIN pg_constraint con ON con.contypid = d.refobjid \
     JOIN pg_depend cd ON cd.classid = 'pg_constraint'::regclass \
       AND cd.objid = con.oid AND cd.refclassid = 'pg_proc'::regclass \
     WHERE d.classid IN ('pg_rewrite'::regclass, 'pg_proc'::regclass) \
       AND d.refclassid = 'pg_type'::regclass \
       AND (d.classid = 'pg_proc'::regclass OR d.objid IN (SELECT oid FROM viewrule)) \
 ), fn_reach AS ( \
     SELECT df.objid AS rule, df.fn FROM dep_fn df \
     WHERE df.classid = 'pg_rewrite'::regclass \
     UNION \
     SELECT r.rule, df.fn FROM fn_reach r \
     JOIN dep_fn df ON df.classid = 'pg_proc'::regclass AND df.objid = r.fn \
 ), rel_edge AS ( \
     SELECT DISTINCT r.ev_class AS dependent, d.refobjid AS source \
     FROM pg_depend d \
     JOIN viewrule r ON r.oid = d.objid \
     WHERE d.classid = 'pg_rewrite'::regclass \
       AND d.refclassid = 'pg_class'::regclass \
       AND d.refobjid <> r.ev_class \
     UNION \
     SELECT DISTINCT r.ev_class AS dependent, fd.refobjid AS source \
     FROM viewrule r \
     JOIN fn_reach fr ON fr.rule = r.oid \
     JOIN pg_depend fd ON fd.classid = 'pg_proc'::regclass \
       AND fd.objid = fr.fn AND fd.refclassid = 'pg_class'::regclass \
     WHERE fd.refobjid <> r.ev_class \
 ), reach AS ( \
     SELECT m.oid AS dependent, e.source FROM mv m \
     JOIN rel_edge e ON e.dependent = m.oid \
     UNION \
     SELECT h.dependent, e.source FROM reach h \
     JOIN rel_edge e ON e.dependent = h.source \
     WHERE h.source NOT IN (SELECT oid FROM mv) \
 ), edge AS ( \
     SELECT DISTINCT dependent, source FROM reach \
     WHERE source IN (SELECT oid FROM mv) \
 ), needed AS ( \
     SELECT oid FROM mv WHERE relispopulated \
     UNION \
     SELECT e.source FROM edge e JOIN needed n ON n.oid = e.dependent \
 ), nedge AS ( \
     SELECT dependent, source FROM edge WHERE dependent IN (SELECT oid FROM needed) \
 )";

/// Tables a statement naming them can fire a user-defined rewrite rule on.
///
/// Unlike triggers this needs no walk up `pg_inherits`: measured on
/// `PostgreSQL` 16, a rule on a leaf partition or an inheritance child does not
/// fire for a statement naming the parent, because rewriting happens against the
/// relation the query names. `_RETURN` is the `SELECT` rule every view carries,
/// and `ev_enabled` follows the same `O`/`A` rule as `tgenabled`.
///
/// `extra` is an additional `pg_rewrite` predicate, e.g. restricting the event.
pub(super) fn rules_reaching(extra: &str) -> String {
    format!(
        "SELECT DISTINCT rel.relname AS name FROM pg_rewrite r \
         JOIN pg_class rel ON rel.oid = r.ev_class \
         JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
         WHERE r.rulename <> '_RETURN' AND r.ev_enabled IN ('O', 'A') {extra}"
    )
}

/// Tables a statement naming them can fire a user-defined trigger on.
///
/// Two catalog rules decide this, and both have bitten this command:
///
/// - **`tgenabled`.** A trigger disabled with `ALTER TABLE ... DISABLE TRIGGER`
///   stays in the catalog and cannot fire — and disabling it is exactly what the
///   trigger warning and the emptying refusal tell operators to do, so counting
///   it would make the documented remedy do nothing. `O` fires for an ordinary
///   session and `A` fires always; `D` never fires, and `R` only under
///   `session_replication_role = replica`, which a scrub does not set.
///
/// - **Row versus statement level, walking up `pg_inherits`.** A statement
///   naming a partitioned parent (or a legacy `INHERITS` parent) fires
///   **row-level** triggers declared on the children, so a row trigger anywhere
///   below a table has to mark that table. It does **not** fire their
///   statement-level triggers — measured on `PostgreSQL` 16, for both inheritance
///   flavours — so those mark only the table they are declared on. Propagating
///   them would refuse a run over a trigger that cannot execute.
///
/// Descendants need no walk: a trigger on a partitioned parent is cloned onto
/// its partitions, and the parent is already named.
///
/// `extra` is an additional `pg_trigger` predicate, e.g. restricting the event.
pub(super) fn triggers_reaching(extra: &str) -> String {
    format!(
        "WITH RECURSIVE fires AS ( \
           SELECT t.tgrelid AS oid, (t.tgtype & 1) <> 0 AS by_row FROM pg_trigger t \
           WHERE NOT t.tgisinternal AND t.tgenabled IN ('O', 'A') {extra}\
         ), ancestry AS ( \
           SELECT oid, by_row FROM fires \
           UNION \
           SELECT i.inhparent, true FROM pg_inherits i \
           JOIN ancestry a ON a.oid = i.inhrelid AND a.by_row \
         ) \
         SELECT DISTINCT rel.relname AS name FROM ancestry a \
         JOIN pg_class rel ON rel.oid = a.oid \
         JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public'"
    )
}
