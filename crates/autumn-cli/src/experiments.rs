//! `autumn experiments` — inspect and manage A/B experiments at runtime.
//!
//! All commands connect directly to the configured Postgres database over a
//! native `tokio_postgres` connection (see issue #1243) — no `psql` binary
//! required. The database URL is resolved from `autumn.toml`, profile
//! overrides, or the `AUTUMN_DATABASE__PRIMARY_URL` / `AUTUMN_DATABASE__URL`
//! / `DATABASE_URL` environment variables.
//!
//! # Commands
//!
//! ```text
//! autumn experiments list                                  # list all experiments
//! autumn experiments status <name>                         # show experiment details
//! autumn experiments set-weights <name> <v=w,v=w,...>      # update variant weights
//! autumn experiments conclude <name> <winner>              # pin winner, stop assignments
//! autumn experiments override <name> <actor_id> <variant>  # pin actor to variant (QA/staff)
//! autumn experiments srm <name>                            # sample ratio mismatch check
//! ```

use crate::exit::Exit;
use crate::pg::{self, ResultExt as _};
use crate::srm;

// ── Options ───────────────────────────────────────────────────────────────────

/// Options for `autumn experiments list`.
pub struct ListOptions;

/// Options for `autumn experiments status <name>`.
pub struct StatusOptions {
    pub name: String,
}

/// Options for `autumn experiments set-weights <name> <variants>`.
pub struct SetWeightsOptions {
    pub name: String,
    /// Comma-separated `variant=weight` pairs, e.g. `"control=50,treatment=50"`.
    pub weights: String,
    pub actor: Option<String>,
}

/// Options for `autumn experiments conclude <name> <winner>`.
pub struct ConcludeOptions {
    pub name: String,
    pub winner: String,
    pub actor: Option<String>,
}

/// Options for `autumn experiments override <name> <actor_id> <variant>`.
pub struct OverrideOptions {
    pub name: String,
    pub actor_id: String,
    pub variant: String,
    pub actor: Option<String>,
}

/// Options for `autumn experiments srm <name>`.
pub struct SrmOptions {
    pub name: String,
    /// Significance level for the chi-square test.
    pub alpha: f64,
    /// Print the report as JSON instead of a table.
    pub json: bool,
    /// Seconds after the last weight change before assignments count.
    pub settle_secs: u32,
}

// ── SQL helpers ──────────────────────────────────────────────────────────────

const LIST_SQL: &str = "SELECT name, state::text, \
    (SELECT string_agg((v->>'name') || '=' || (v->>'weight'), ', ' ORDER BY v->>'name') \
        FROM jsonb_array_elements(variants::jsonb) v) AS variants, \
    winner, updated_at::text AS updated_at \
    FROM autumn_experiments ORDER BY name;";

const STATUS_SQL: &str = "SELECT name, description, state::text, variants::text, winner, \
    exclusion_group, updated_at::text AS updated_at \
    FROM autumn_experiments WHERE name = $1;";

// The SRM window opens at the last change that could have set the weights. Sticky assignments
// made under earlier weights were bucketed against a split the experiment no longer has, so they
// are left out. `created` and `updated` come from the app and the admin plugin, `set_weights` from
// the app (bare) and this CLI (`set_weights=<json>`). Replicas serve a cached config while they
// reload, so the window opens `$2` seconds after the change: an assignment bucketed under the old
// weights in that gap would otherwise count against the new ones for good. A macro, so `concat!`
// can splice it into both queries below.
macro_rules! srm_window_start {
    () => {
        "SELECT MAX(changed_at) + make_interval(secs => $2::float8) \
         FROM autumn_experiment_changes \
         WHERE experiment = $1 \
         AND (mutation IN ('created', 'updated') OR left(mutation, 11) = 'set_weights')"
    };
}

/// How long after a weight change the SRM window opens when the caller gives
/// no `--settle`: well past the seconds a replica takes to reload.
pub const DEFAULT_SRM_SETTLE_SECS: u32 = 300;

const SRM_CONFIG_SQL: &str = concat!(
    "SELECT state::text, variants::text, (",
    srm_window_start!(),
    ")::text AS since FROM autumn_experiments WHERE name = $1;"
);

// Overrides are pinned by hand, not bucketed, so they say nothing about the bucketer.
const SRM_COUNTS_SQL: &str = concat!(
    "SELECT variant, COUNT(*)::text FROM autumn_experiment_assignments \
     WHERE experiment = $1 AND NOT is_override \
     AND assigned_at >= COALESCE((",
    srm_window_start!(),
    "), '-infinity'::timestamptz) \
     GROUP BY variant ORDER BY variant;"
);

// Each mutation below checks its guard in its own WHERE/EXISTS clause rather than in a separate
// SELECT, so the check is atomic with the write and leaves no TOCTOU window. Zero rows affected
// is the failure signal (see `pg::execute_with_audit`).
const SET_WEIGHTS_SQL: &str = "UPDATE autumn_experiments SET variants = $1::jsonb, updated_at = NOW() \
    WHERE name = $2 AND state NOT IN ('concluded', 'archived');";

const CONCLUDE_SQL: &str = "UPDATE autumn_experiments SET state = 'concluded', winner = $1, \
    updated_at = NOW() \
    WHERE name = $2 AND state != 'archived' AND EXISTS ( \
        SELECT 1 FROM jsonb_array_elements(variants::jsonb) v WHERE v->>'name' = $1 \
    );";

const OVERRIDE_UPSERT_SQL: &str = "INSERT INTO autumn_experiment_overrides (experiment, actor, variant) \
    SELECT $1, $2, $3 WHERE EXISTS ( \
        SELECT 1 FROM autumn_experiments, jsonb_array_elements(variants::jsonb) v \
        WHERE name = $1 AND v->>'name' = $3 \
    ) \
    ON CONFLICT (experiment, actor) DO UPDATE SET variant = $3;";

// Shared audit-log insert for every mutation below; the DB trigger on this
// table fans out `NOTIFY autumn_experiments, <name>` to running replicas.
const EXPERIMENT_AUDIT_SQL: &str =
    "INSERT INTO autumn_experiment_changes (experiment, mutation, actor) VALUES ($1, $2, $3);";

// ── Public runners ────────────────────────────────────────────────────────────

/// Run `autumn experiments list`.
pub fn run_list(_opts: &ListOptions) -> Result<(), Exit> {
    let db_url = resolve_database_url()?;
    let rows = pg::block_on_or_exit("experiments list", async {
        let client = pg::connect("experiments list", &db_url).await?;
        client.query(LIST_SQL, &[]).await.pg()
    })?;
    pg::print_table(
        &["name", "state", "variants", "winner", "updated_at"],
        &rows.iter().map(pg::row_to_strings).collect::<Vec<_>>(),
    );
    Ok(())
}

/// Run `autumn experiments status <name>`.
pub fn run_status(opts: &StatusOptions) -> Result<(), Exit> {
    let db_url = resolve_database_url()?;
    let rows = pg::block_on_or_exit("experiments status", async {
        let client = pg::connect("experiments status", &db_url).await?;
        client.query(STATUS_SQL, &[&opts.name]).await.pg()
    })?;
    if rows.is_empty() {
        return Err(pg::failure(
            "experiments status",
            format!("experiment '{}' not found", opts.name),
        ));
    }
    pg::print_table(
        &[
            "name",
            "description",
            "state",
            "variants",
            "winner",
            "exclusion_group",
            "updated_at",
        ],
        &rows.iter().map(pg::row_to_strings).collect::<Vec<_>>(),
    );
    Ok(())
}

/// Run `autumn experiments set-weights <name> <weights>`.
pub fn run_set_weights(opts: &SetWeightsOptions) -> Result<(), Exit> {
    let db_url = resolve_database_url()?;
    let actor = opts.actor.as_deref().unwrap_or("cli");
    let variants_json = parse_weights_to_json(&opts.weights)
        .map_err(|e| pg::failure("experiments set-weights", e))?;
    let mutation = format!("set_weights={variants_json}");
    // Bind a JSON value, not a string: the `$1::jsonb` cast makes Postgres type the parameter as
    // jsonb, and `ToSql` for `String`/`&str` only accepts text types.
    let variants_value: serde_json::Value = serde_json::from_str(&variants_json)
        .map_err(|e| pg::failure("experiments set-weights", e))?;
    let not_found = format!(
        "experiment '{}' does not exist or is concluded/archived",
        opts.name
    );
    pg::block_on_or_exit("experiments set-weights", async {
        let mut client = pg::connect("experiments set-weights", &db_url).await?;
        pg::execute_with_audit(
            &mut client,
            SET_WEIGHTS_SQL,
            &[&variants_value, &opts.name],
            Some(&not_found),
            EXPERIMENT_AUDIT_SQL,
            &[&opts.name, &mutation, &actor],
        )
        .await
    })?;
    println!(
        "✓ Experiment '{}' weights updated to {}.",
        opts.name, opts.weights
    );
    Ok(())
}

/// Run `autumn experiments conclude <name> <winner>`.
pub fn run_conclude(opts: &ConcludeOptions) -> Result<(), Exit> {
    let db_url = resolve_database_url()?;
    let actor = opts.actor.as_deref().unwrap_or("cli");
    let mutation = format!("concluded={}", opts.winner);
    let not_found = format!(
        "'{}' is not a variant of a non-archived experiment '{}'",
        opts.winner, opts.name
    );
    pg::block_on_or_exit("experiments conclude", async {
        let mut client = pg::connect("experiments conclude", &db_url).await?;
        pg::execute_with_audit(
            &mut client,
            CONCLUDE_SQL,
            &[&opts.winner, &opts.name],
            Some(&not_found),
            EXPERIMENT_AUDIT_SQL,
            &[&opts.name, &mutation, &actor],
        )
        .await
    })?;
    println!(
        "✓ Experiment '{}' concluded with winner '{}'.",
        opts.name, opts.winner
    );
    Ok(())
}

/// Run `autumn experiments override <name> <actor_id> <variant>`.
pub fn run_override(opts: &OverrideOptions) -> Result<(), Exit> {
    let db_url = resolve_database_url()?;
    let actor = opts.actor.as_deref().unwrap_or("cli");
    let mutation = format!("override={}:{}", opts.actor_id, opts.variant);
    let not_found = format!(
        "'{}' is not a variant of experiment '{}'",
        opts.variant, opts.name
    );
    pg::block_on_or_exit("experiments override", async {
        let mut client = pg::connect("experiments override", &db_url).await?;
        pg::execute_with_audit(
            &mut client,
            OVERRIDE_UPSERT_SQL,
            &[&opts.name, &opts.actor_id, &opts.variant],
            Some(&not_found),
            EXPERIMENT_AUDIT_SQL,
            &[&opts.name, &mutation, &actor],
        )
        .await
    })?;
    println!(
        "✓ Actor '{}' pinned to variant '{}' in experiment '{}'.",
        opts.actor_id, opts.variant, opts.name
    );
    Ok(())
}

/// Run `autumn experiments srm <name>`.
///
/// Exits 0 when the split is healthy or there is too little to test, and 3 on
/// a sample ratio mismatch (1 and 2 are taken by command and connection
/// errors).
pub fn run_srm(opts: &SrmOptions) -> Result<(), Exit> {
    let db_url = resolve_database_url()?;
    let (config_rows, count_rows) = pg::block_on_or_exit("experiments srm", async {
        let mut client = pg::connect("experiments srm", &db_url).await?;
        // One snapshot for both reads: a weight change committed between them
        // would otherwise test new-split counts against the old weights.
        let txn = client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .pg()?;
        let settle = f64::from(opts.settle_secs);
        let config = txn
            .query(SRM_CONFIG_SQL, &[&opts.name, &settle])
            .await
            .pg()?;
        let counts = txn
            .query(SRM_COUNTS_SQL, &[&opts.name, &settle])
            .await
            .pg()?;
        txn.commit().await.pg()?;
        Ok((config, counts))
    })?;
    let Some(config) = config_rows.first().map(pg::row_to_strings) else {
        return Err(pg::failure(
            "experiments srm",
            format!("experiment '{}' not found", opts.name),
        ));
    };
    let variants_json = config.get(1).cloned().flatten().unwrap_or_default();
    let since = config.get(2).cloned().flatten();
    let counts: Vec<Vec<Option<String>>> = count_rows.iter().map(pg::row_to_strings).collect();
    let (arms, unknown) =
        srm_arms(&variants_json, &counts).map_err(|e| pg::failure("experiments srm", e))?;

    let report = srm::judge(&arms, &unknown, opts.alpha);
    if opts.json {
        println!(
            "{}",
            srm::render_json(&opts.name, since.as_deref(), &report)
        );
    } else {
        let window = since.as_deref().map_or_else(
            || "all assignments".to_owned(),
            |s| format!("assignments from {s}, once the last weight change settled"),
        );
        print!("{}", srm::render_text(&opts.name, &window, &report));
    }
    if report.verdict == srm::Verdict::Mismatch {
        return Err(Exit::silent(3));
    }
    Ok(())
}

/// Configured variants with their counts, and counts for unknown variant names.
type SrmCounts = (Vec<srm::Arm>, Vec<(String, u64)>);

/// Pair the configured variants (a `[{"name", "weight"}]` JSON array) with
/// `(variant, count)` rows. Counts for names the configuration does not have
/// come back separately.
fn srm_arms(variants_json: &str, counts: &[Vec<Option<String>>]) -> Result<SrmCounts, String> {
    let variants: Vec<serde_json::Value> = serde_json::from_str(variants_json)
        .map_err(|e| format!("variants column is not a JSON array: {e}"))?;
    let mut arms = Vec::with_capacity(variants.len());
    for v in &variants {
        let name = v["name"]
            .as_str()
            .ok_or_else(|| format!("variant without a name: {v}"))?;
        let weight = v["weight"]
            .as_u64()
            .and_then(|w| u32::try_from(w).ok())
            .ok_or_else(|| format!("variant {name:?} has no valid weight: {v}"))?;
        arms.push(srm::Arm {
            name: name.to_owned(),
            weight,
            observed: 0,
        });
    }
    let mut unknown = Vec::new();
    for row in counts {
        let name = row.first().cloned().flatten().unwrap_or_default();
        let count: u64 = row
            .get(1)
            .cloned()
            .flatten()
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| format!("bad assignment count for variant {name:?}"))?;
        match arms.iter_mut().find(|a| a.name == name) {
            Some(arm) => arm.observed += count,
            None => unknown.push((name, count)),
        }
    }
    Ok((arms, unknown))
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Convert `"control=50,treatment=50"` to `[{"name":"control","weight":50},...]`.
/// Returns an error message if any pair is malformed.
fn parse_weights_to_json(weights: &str) -> Result<String, String> {
    let mut parts: Vec<serde_json::Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in weights.split(',') {
        let pair = raw.trim();
        let mut it = pair.splitn(2, '=');
        let name = it.next().unwrap_or("").trim();
        if name.is_empty() {
            return Err(format!(
                "malformed weight spec {pair:?}: variant name is empty"
            ));
        }
        if !seen.insert(name) {
            return Err(format!("duplicate variant name {name:?} in weight spec"));
        }
        let weight_str = it
            .next()
            .ok_or_else(|| format!("malformed weight spec {pair:?}: missing '=<weight>'"))?;
        let weight: u32 = weight_str.trim().parse().map_err(|_| {
            format!("malformed weight spec {pair:?}: weight must be a non-negative integer")
        })?;
        parts.push(serde_json::json!({"name": name, "weight": weight}));
    }
    Ok(serde_json::to_string(&parts).unwrap_or_else(|_| "[]".to_owned()))
}

fn resolve_database_url() -> Result<String, Exit> {
    crate::config::resolve_database_url()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_queries_reference_correct_tables() {
        assert!(LIST_SQL.contains("autumn_experiments"));
        assert!(STATUS_SQL.contains("autumn_experiments"));
        assert!(SET_WEIGHTS_SQL.contains("autumn_experiments"));
        assert!(CONCLUDE_SQL.contains("autumn_experiments"));
        assert!(OVERRIDE_UPSERT_SQL.contains("autumn_experiment_overrides"));
        assert!(EXPERIMENT_AUDIT_SQL.contains("autumn_experiment_changes"));
    }

    #[test]
    fn srm_sql_excludes_overrides_and_opens_at_the_last_weight_change() {
        assert!(SRM_COUNTS_SQL.contains("autumn_experiment_assignments"));
        assert!(SRM_COUNTS_SQL.contains("NOT is_override"));
        for sql in [SRM_CONFIG_SQL, SRM_COUNTS_SQL] {
            assert!(sql.contains("autumn_experiment_changes"), "{sql}");
            assert!(sql.contains("'set_weights'"), "{sql}");
            assert!(sql.contains("'created', 'updated'"), "{sql}");
            assert!(sql.contains("make_interval(secs => $2"), "{sql}");
            assert!(!sql.contains(":'"), "{sql}");
        }
    }

    #[test]
    fn srm_arms_pairs_counts_with_configured_variants() {
        let counts = vec![
            vec![Some("control".to_owned()), Some("510".to_owned())],
            vec![Some("removed".to_owned()), Some("2".to_owned())],
            vec![Some("treatment".to_owned()), Some("490".to_owned())],
        ];
        let (arms, unknown) = srm_arms(
            r#"[{"name":"control","weight":50},{"name":"treatment","weight":50},{"name":"off","weight":0}]"#,
            &counts,
        )
        .unwrap();
        assert_eq!(
            arms.iter()
                .map(|a| (a.name.as_str(), a.weight, a.observed))
                .collect::<Vec<_>>(),
            vec![("control", 50, 510), ("treatment", 50, 490), ("off", 0, 0)]
        );
        assert_eq!(unknown, vec![("removed".to_owned(), 2)]);
    }

    #[test]
    fn srm_arms_rejects_malformed_rows() {
        assert!(srm_arms("{}", &[]).unwrap_err().contains("JSON array"));
        assert!(
            srm_arms(r#"[{"weight":1}]"#, &[])
                .unwrap_err()
                .contains("without a name")
        );
        assert!(
            srm_arms(r#"[{"name":"a","weight":-1}]"#, &[])
                .unwrap_err()
                .contains("weight")
        );
        let bad = vec![vec![Some("a".to_owned()), Some("many".to_owned())]];
        assert!(
            srm_arms(r#"[{"name":"a","weight":1}]"#, &bad)
                .unwrap_err()
                .contains("count")
        );
    }

    #[test]
    fn conclude_sql_sets_winner_and_state() {
        assert!(CONCLUDE_SQL.contains("state = 'concluded'"));
        assert!(CONCLUDE_SQL.contains("winner = $"));
    }

    #[test]
    fn override_sql_uses_upsert() {
        assert!(
            OVERRIDE_UPSERT_SQL.contains("ON CONFLICT"),
            "override SQL must use INSERT ... ON CONFLICT"
        );
    }

    // Each guard lives in the mutation's own WHERE/EXISTS clause, so no concurrent change can land
    // between the check and the write (#1243).

    #[test]
    fn conclude_sql_validates_winner_in_variants_atomically() {
        assert!(
            CONCLUDE_SQL.contains("EXISTS") && CONCLUDE_SQL.contains("jsonb_array_elements"),
            "conclude SQL must check winner against variants in its own WHERE clause: {CONCLUDE_SQL}"
        );
    }

    #[test]
    fn override_sql_validates_variant_in_variants_atomically() {
        assert!(
            OVERRIDE_UPSERT_SQL.contains("EXISTS")
                && OVERRIDE_UPSERT_SQL.contains("jsonb_array_elements"),
            "override SQL must check variant against variants in its own WHERE clause: {OVERRIDE_UPSERT_SQL}"
        );
    }

    #[test]
    fn set_weights_sql_guards_non_editable_states_in_its_own_where_clause() {
        assert!(
            SET_WEIGHTS_SQL.contains("concluded") && SET_WEIGHTS_SQL.contains("archived"),
            "set_weights SQL must reject concluded and archived experiments in its own WHERE clause: {SET_WEIGHTS_SQL}"
        );
    }

    #[test]
    fn conclude_sql_guards_against_archived_in_its_own_where_clause() {
        assert!(
            CONCLUDE_SQL.contains("archived"),
            "conclude SQL must reject archived experiments in its own WHERE clause: {CONCLUDE_SQL}"
        );
    }

    #[test]
    fn no_mutation_sql_is_a_separate_pre_transaction_check() {
        for sql in [SET_WEIGHTS_SQL, CONCLUDE_SQL, OVERRIDE_UPSERT_SQL] {
            assert!(
                !sql.trim_start().to_uppercase().starts_with("SELECT COUNT"),
                "guard must be folded into the mutation, not a separate COUNT(*) check: {sql}"
            );
        }
    }

    // SQL runs through tokio_postgres, not a psql shell-out (#1243).

    #[test]
    fn no_sql_constant_uses_psql_variable_syntax() {
        for sql in [
            LIST_SQL,
            STATUS_SQL,
            SET_WEIGHTS_SQL,
            CONCLUDE_SQL,
            OVERRIDE_UPSERT_SQL,
            EXPERIMENT_AUDIT_SQL,
        ] {
            assert!(
                !sql.contains(":'"),
                "SQL must use native $n placeholders, not psql variable substitution: {sql}"
            );
        }
    }

    #[test]
    fn no_sql_constant_uses_textual_transaction_control_or_division_hack() {
        for sql in [SET_WEIGHTS_SQL, CONCLUDE_SQL, OVERRIDE_UPSERT_SQL] {
            assert!(!sql.contains("BEGIN;"), "no textual BEGIN: {sql}");
            assert!(!sql.contains("COMMIT;"), "no textual COMMIT: {sql}");
            assert!(
                !sql.contains("1/("),
                "no division-by-zero existence hack: {sql}"
            );
        }
    }

    #[test]
    fn module_does_not_shell_out_to_psql() {
        let src = include_str!("experiments.rs");
        assert!(
            !src.contains("Command::new(\"psql\")"),
            "experiments.rs must not shell out to the psql binary (issue #1243)"
        );
    }

    #[test]
    fn parse_weights_to_json_produces_valid_json() {
        let json = parse_weights_to_json("control=50,treatment=50").unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).expect("invalid JSON");
        let arr = v.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["name"], "control");
        assert_eq!(arr[0]["weight"], 50);
        assert_eq!(arr[1]["name"], "treatment");
        assert_eq!(arr[1]["weight"], 50);
    }

    #[test]
    fn parse_weights_handles_three_variants() {
        let json = parse_weights_to_json("control=33,treatment_a=33,treatment_b=34").unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).expect("invalid JSON");
        assert_eq!(v.as_array().unwrap().len(), 3);
    }

    #[test]
    fn parse_weights_handles_whitespace() {
        let json = parse_weights_to_json(" control = 50 , treatment = 50 ").unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let arr = v.as_array().unwrap();
        assert_eq!(arr[0]["name"], "control");
    }

    #[test]
    fn parse_weights_errors_on_missing_equals() {
        let err = parse_weights_to_json("control50").unwrap_err();
        assert!(
            err.contains("malformed"),
            "expected malformed error, got: {err}"
        );
    }

    #[test]
    fn parse_weights_errors_on_non_integer_weight() {
        let err = parse_weights_to_json("control=abc").unwrap_err();
        assert!(
            err.contains("integer"),
            "expected integer error, got: {err}"
        );
    }
}
