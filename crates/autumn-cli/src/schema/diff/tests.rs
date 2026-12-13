use super::compute::{
    baseline_unique_index_covers, column_participates_in_fk, column_types_equivalent,
    definition_references_column, diff_schema, index_depends_on_column,
};
use super::emit::{
    SchemaContext, emit_down_sql, emit_down_sql_with_context, emit_up_sql, emit_up_sql_with_context,
};
use super::guard::{PG_MAX_IDENTIFIER_BYTES, bounded_pg_identifier, guard_plan};
use super::render::{
    emit_create_table, index_sql, pk_kind_for, render_column_def, render_create_table_body,
    single_pk_column,
};
use super::sqlite_rebuild::{RebuildLeg, render_sqlite_rebuild};

use super::*;
use autumn_schema_core::{ForeignKey, ForeignKeyAction, IdKind, SerialKind, Table};

use crate::schema::parse::SchemaDiagnostic;

// -- fixture helpers -----------------------------------------------------

fn col(name: &str, ty: ColumnType) -> Column {
    Column::new(name, ty)
}

/// A `posts` table with an `id` `BigSerial` PK plus the given extra columns.
fn posts_with(columns: Vec<Column>) -> Table {
    let mut t = Table::new("posts", Backend::Postgres);
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    t.columns.extend(columns);
    t
}

/// A managed table `name` with a `BigSerial` `id` PK plus one extra column
/// (used to build cross-referencing new tables in the topo-order tests).
fn posts_ref_table(name: &str, extra: Column) -> Table {
    let mut t = Table::new(name, Backend::Postgres);
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    t.columns.push(extra);
    t
}

fn parsed(tables: Vec<Table>, diagnostics: Vec<SchemaDiagnostic>) -> ParsedSchema {
    ParsedSchema {
        diagnostics,
        ..ParsedSchema::from_tables(tables)
    }
}

fn diag(model: &str, table: &str, field: &str) -> SchemaDiagnostic {
    SchemaDiagnostic {
        model: model.to_owned(),
        table: table.to_owned(),
        field: field.to_owned(),
        rust_type: "Unknown".to_owned(),
        message: format!("skipped {model}.{field}"),
    }
}

const DEFAULT_OPTS: DiffOptions = DiffOptions {
    allow_destructive: false,
    definitions_authoritative: false,
};
const ALLOW: DiffOptions = DiffOptions {
    allow_destructive: true,
    definitions_authoritative: false,
};
const AUTHORITATIVE: DiffOptions = DiffOptions {
    allow_destructive: false,
    definitions_authoritative: true,
};

/// `posts` with an explicit `serial` marker on its `id` PK (index 0).
fn posts_with_id_serial(kind: Option<SerialKind>) -> Table {
    let mut t = posts_with(vec![]);
    t.columns[0].serial = kind;
    t
}

// -- serial-marker three-state compatibility -----------------------------

#[test]
fn serial_marker_legacy_none_is_compatible_with_parser_bigserial() {
    // A legacy snapshot has `id.serial = None`; the parser marks `#[id]` as
    // `Some(BigSerial)`. Flagging that as a PK change would break every existing
    // snapshot, in either diff mode.
    let legacy = vec![posts_with_id_serial(None)];
    let model = posts_with_id_serial(Some(SerialKind::BigSerial));
    for opts in [DEFAULT_OPTS, AUTHORITATIVE] {
        let plan = diff_schema(&legacy, &parsed(vec![model.clone()], vec![]), opts);
        assert!(
            !plan
                .changes
                .iter()
                .any(|c| matches!(c, SchemaChange::PrimaryKeyChange { .. })),
            "legacy None vs Some(BigSerial) must be compatible ({opts:?}): {:?}",
            plan.changes
        );
    }
}

#[test]
fn serial_marker_matching_bigserial_is_clean() {
    let base = vec![posts_with_id_serial(Some(SerialKind::BigSerial))];
    let want = posts_with_id_serial(Some(SerialKind::BigSerial));
    let plan = diff_schema(&base, &parsed(vec![want], vec![]), DEFAULT_OPTS);
    assert!(
        plan.changes.is_empty(),
        "matching markers: {:?}",
        plan.changes
    );
}

#[test]
fn serial_marker_plain_conflicts_with_bigserial() {
    // Both markers explicit: a plain BIGINT PK vs a `BigSerial` model is a real
    // id-generation change, refused as a primary-key change.
    let base = vec![posts_with_id_serial(Some(SerialKind::Plain))];
    let want = posts_with_id_serial(Some(SerialKind::BigSerial));
    let plan = diff_schema(&base, &parsed(vec![want], vec![]), DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::PrimaryKeyChange {
            table: "posts".to_owned(),
        }]
    );
}

// -- identity-clause drift -----------------------------------------------

#[test]
fn identity_change_flagged_only_in_authoritative_diff() {
    // The `id` identity clause differs (`ALWAYS` vs plain). An authoritative diff flags it
    // as the refused `IdentityChange`; the parser cannot express identity, so in a model
    // diff a desired `None` means unknown and is retained.
    let mut base_id = posts_with_id_serial(Some(SerialKind::BigSerial));
    base_id.columns[0].identity = Some("ALWAYS".to_owned());
    let base = vec![base_id];
    let want = posts_with_id_serial(Some(SerialKind::BigSerial)); // identity: None

    let auth = diff_schema(&base, &parsed(vec![want.clone()], vec![]), AUTHORITATIVE);
    assert!(
        auth.changes.iter().any(|c| matches!(
            c,
            SchemaChange::IdentityChange { table, column } if table == "posts" && column == "id"
        )),
        "authoritative diff flags the identity change: {:?}",
        auth.changes
    );
    // The refused marker is rejected by the guard (no override).
    assert!(matches!(
        guard_plan(&auth, AUTHORITATIVE).unwrap_err(),
        DiffError::IdentityChange { .. }
    ));

    let model = diff_schema(&base, &parsed(vec![want], vec![]), DEFAULT_OPTS);
    assert!(
        !model
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::IdentityChange { .. })),
        "model diff never flags an identity change: {:?}",
        model.changes
    );
}

// -- structural diff -----------------------------------------------------

#[test]
fn no_op_identical_returns_empty_plan() {
    let base = vec![posts_with(vec![col("body", ColumnType::Text)])];
    let want = parsed(
        vec![posts_with(vec![col("body", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert!(plan.is_empty(), "identical schemas → empty plan: {plan:?}");
}

#[test]
fn add_column_emits_add_column() {
    let base = vec![posts_with(vec![])];
    let mut bio = col("bio", ColumnType::Text);
    bio.nullable = true;
    let want = parsed(vec![posts_with(vec![bio.clone()])], vec![]);
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(plan.changes.len(), 1);
    match &plan.changes[0] {
        SchemaChange::AddColumn { table, column } => {
            assert_eq!(table, "posts");
            assert_eq!(column, &bio);
        }
        other => panic!("expected AddColumn, got {other:?}"),
    }
}

#[test]
fn drop_column_present_in_plan_carries_baseline_column() {
    let nickname = col("nickname", ColumnType::Text);
    let base = vec![posts_with(vec![nickname.clone()])];
    let want = parsed(vec![posts_with(vec![])], vec![]);
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(plan.changes.len(), 1);
    match &plan.changes[0] {
        SchemaChange::DropColumn { table, column } => {
            assert_eq!(table, "posts");
            assert_eq!(column, &nickname, "carries the baseline column for down");
        }
        other => panic!("expected DropColumn, got {other:?}"),
    }
}

#[test]
fn alter_column_type_int32_to_int64() {
    let base = vec![posts_with(vec![col("views", ColumnType::Int32)])];
    let want = parsed(
        vec![posts_with(vec![col("views", ColumnType::Int64)])],
        vec![],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::AlterColumnType {
            table: "posts".to_owned(),
            column: "views".to_owned(),
            from: ColumnType::Int32,
            to: ColumnType::Int64,
        }]
    );
}

#[test]
fn nullable_to_not_null_emits_set_not_null() {
    let mut nullable_bio = col("bio", ColumnType::Text);
    nullable_bio.nullable = true;
    let base = vec![posts_with(vec![nullable_bio])];
    let want = parsed(vec![posts_with(vec![col("bio", ColumnType::Text)])], vec![]);
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::SetNotNull {
            table: "posts".to_owned(),
            column: "bio".to_owned(),
        }]
    );
}

#[test]
fn not_null_to_nullable_emits_drop_not_null() {
    let base = vec![posts_with(vec![col("bio", ColumnType::Text)])];
    let mut nullable_bio = col("bio", ColumnType::Text);
    nullable_bio.nullable = true;
    let want = parsed(vec![posts_with(vec![nullable_bio])], vec![]);
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::DropNotNull {
            table: "posts".to_owned(),
            column: "bio".to_owned(),
        }]
    );
}

#[test]
fn set_default_added() {
    let base = vec![posts_with(vec![col("created_at", ColumnType::Timestamp)])];
    let mut created = col("created_at", ColumnType::Timestamp);
    created.default = Some(ColumnDefault::Now);
    let want = parsed(vec![posts_with(vec![created])], vec![]);
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::SetDefault {
            table: "posts".to_owned(),
            column: "created_at".to_owned(),
            to: ColumnDefault::Now,
            from: None,
        }]
    );
}

#[test]
fn add_index_and_drop_index_by_name() {
    let idx = Index {
        name: "idx_posts_body".to_owned(),
        columns: vec!["body".to_owned()],
        unique: false,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    // desired gains the index.
    let base = vec![posts_with(vec![col("body", ColumnType::Text)])];
    let mut want_table = posts_with(vec![col("body", ColumnType::Text)]);
    want_table.indexes.push(idx.clone());
    let plan = diff_schema(&base, &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::AddIndex {
            table: "posts".to_owned(),
            index: idx.clone(),
        }]
    );

    // baseline has it, desired dropped it — DropIndex carries the baseline.
    let mut base_table = posts_with(vec![col("body", ColumnType::Text)]);
    base_table.indexes.push(idx.clone());
    let want = parsed(
        vec![posts_with(vec![col("body", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&[base_table], &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::DropIndex {
            table: "posts".to_owned(),
            index: idx,
        }]
    );
}

/// A `definition`-carrying (expression/partial) index that the model DSL can
/// never express: an expression index on `lower(email)`.
fn expr_index() -> Index {
    Index {
        name: "idx_posts_lower_body".to_owned(),
        columns: vec!["body".to_owned()],
        unique: false,
        definition: Some("CREATE INDEX idx_posts_lower_body ON posts (lower(body))".to_owned()),
        is_partial: false,
        key_columns: Vec::new(),
    }
}

/// Model diff (`DEFAULT_OPTS`, `definitions_authoritative: false`): a
/// baseline-only `definition` index absent from the desired (model) side is
/// **retained** — the model DSL cannot express it, so its absence is a parser
/// gap, not a removal. NO `DropIndex` is emitted.
#[test]
fn model_diff_retains_baseline_only_definition_index() {
    let mut base_table = posts_with(vec![col("body", ColumnType::Text)]);
    base_table.indexes.push(expr_index());
    let want = parsed(
        vec![posts_with(vec![col("body", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&[base_table], &want, DEFAULT_OPTS);
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::DropIndex { .. })),
        "model diff must retain (not drop) an unmodellable definition index; got {:?}",
        plan.changes
    );
}

/// Model diff: a baseline constraint-owned index (a brownfield `UNIQUE`
/// constraint's auto-created index, retained by `schema pull` via its
/// `definition`) absent from the desired (model) side is **retained** — no
/// `DropIndex`. This is the load-bearing case: Postgres rejects dropping an
/// index that backs a constraint, so emitting a `DROP INDEX` would produce a
/// failing migration. Retention is purely `definition`-based, so the same code
/// path that preserves expression/partial indexes preserves this one.
#[test]
fn model_diff_retains_constraint_owned_unique_index() {
    let constraint_idx = Index {
        name: "users_email_key".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some(
            "CREATE UNIQUE INDEX users_email_key ON public.users USING btree (email)".to_owned(),
        ),
        is_partial: false,
        key_columns: vec!["email".to_owned()],
    };
    let mut base_table = posts_with(vec![col("email", ColumnType::Text)]);
    base_table.indexes.push(constraint_idx);
    let want = parsed(
        vec![posts_with(vec![col("email", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&[base_table], &want, DEFAULT_OPTS);
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::DropIndex { .. })),
        "model diff must retain (not drop) a constraint-owned index; got {:?}",
        plan.changes
    );
}

/// Brownfield adoption (the P2 fix): a table pulled with `email TEXT UNIQUE`
/// retains the constraint-owned unique index Postgres named `accounts_email_key`
/// (`definition: Some(..)`, `unique`, columns `[email]`). The user then writes
/// the natural model `Account { id, email }` with `#[unique]` on `email`, whose
/// parser emits a differently-named unique index `idx_accounts_email_unique`
/// over `[email]` (`definition: None`). A model diff must recognize the existing
/// unique index as already satisfying the desired `#[unique]` — emitting NEITHER
/// an `AddIndex` (which `guard_plan` would reject on a populated table) NOR a
/// `DropIndex` for the retained constraint index. The plan must be clean.
#[test]
fn model_diff_existing_unique_index_satisfies_model_unique_by_columns() {
    let constraint_idx = Index {
        name: "accounts_email_key".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some(
            "CREATE UNIQUE INDEX accounts_email_key ON public.accounts USING btree (email)"
                .to_owned(),
        ),
        is_partial: false,
        key_columns: vec!["email".to_owned()],
    };
    let mut base_table = posts_with(vec![col("email", ColumnType::Text)]);
    base_table.indexes.push(constraint_idx);

    // Desired (model): the parser-emitted, differently-named unique index.
    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let plan = diff_schema(
        &[base_table],
        &parsed(vec![want_table], vec![]),
        DEFAULT_OPTS,
    );
    assert!(
        plan.changes.is_empty(),
        "existing unique index over the same column set must satisfy the model \
             #[unique]; expected a clean plan, got {:?}",
        plan.changes
    );
    // And the whole plan must pass the policy guard (no dedup refusal).
    assert!(
        guard_plan(&plan, DEFAULT_OPTS).is_ok(),
        "clean plan must not trip guard_plan"
    );
}

/// P1 (retain covering unique): a baseline **definition-less** unique index under
/// a NON-model name (`accounts_email_uq`) that covers the model's `#[unique]`
/// (whose own `AddIndex` is suppressed as already-satisfied) must be RETAINED — a
/// `DropIndex` would remove the only uniqueness enforcement with no replacement.
/// The plan must be clean (no `DropIndex`, no `AddIndex`).
#[test]
fn model_diff_retains_differently_named_covering_unique_index() {
    let covering = Index {
        name: "accounts_email_uq".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None, // a plain CREATE UNIQUE INDEX, not a constraint index
        is_partial: false,
        key_columns: Vec::new(),
    };
    let mut base_table = posts_with(vec![col("email", ColumnType::Text)]);
    base_table.indexes.push(covering);
    // Model `#[unique] email` → a differently-named unique index.
    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let plan = diff_schema(
        &[base_table],
        &parsed(vec![want_table], vec![]),
        DEFAULT_OPTS,
    );
    assert!(
        plan.changes.is_empty(),
        "a differently-named covering unique index is RETAINED and the model's \
             matching AddIndex suppressed (same uniqueness, different name): {:?}",
        plan.changes
    );
}

/// The retention is coverage-scoped: a baseline unique index the model does NOT
/// cover (no matching `#[unique]`) still DROPS — the user removed the annotation.
#[test]
fn model_diff_unmatched_baseline_unique_index_still_drops() {
    let orphan = Index {
        name: "posts_nickname_uq".to_owned(),
        columns: vec!["nickname".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    let mut base_table = posts_with(vec![col("nickname", ColumnType::Text)]);
    base_table.indexes.push(orphan);
    // Model keeps the column but declares NO `#[unique]` on it.
    let want_table = posts_with(vec![col("nickname", ColumnType::Text)]);
    let plan = diff_schema(
        &[base_table],
        &parsed(vec![want_table], vec![]),
        DEFAULT_OPTS,
    );
    assert!(
        plan.changes.iter().any(|c| matches!(
            c,
            SchemaChange::DropIndex { index, .. } if index.name == "posts_nickname_uq"
        )),
        "an unmatched baseline unique index must still drop: {:?}",
        plan.changes
    );
}

/// The satisfaction is uniqueness-aware: a desired UNIQUE index over `[email]`
/// is NOT satisfied by a baseline **non-unique** index over `[email]`, so the
/// `AddIndex` is still emitted (the uniqueness is genuinely new).
#[test]
fn model_diff_nonunique_baseline_does_not_satisfy_unique_model_index() {
    let nonunique = Index {
        name: "idx_posts_email".to_owned(),
        columns: vec!["email".to_owned()],
        unique: false,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    let mut base_table = posts_with(vec![col("email", ColumnType::Text)]);
    base_table.indexes.push(nonunique);

    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let plan = diff_schema(
        &[base_table],
        &parsed(vec![want_table], vec![]),
        DEFAULT_OPTS,
    );
    assert!(
        plan.changes.iter().any(|c| matches!(
            c,
            SchemaChange::AddIndex { index, .. } if index.name == "idx_posts_email_unique"
        )),
        "a unique model index over a column with only a non-unique baseline index \
             must still emit AddIndex; got {:?}",
        plan.changes
    );
}

/// Authoritative mode (doctor drift / `pull --dry-run`, both sides introspected)
/// is unaffected: a differently-named desired unique index is NOT suppressed by a
/// column-set match, so real drift (a renamed/added unique index) is still
/// detected. There the brownfield constraint index has the same name on both
/// sides and would match by name; a genuinely new name is genuine drift.
#[test]
fn authoritative_diff_still_emits_add_for_differently_named_unique_index() {
    let constraint_idx = Index {
        name: "accounts_email_key".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some(
            "CREATE UNIQUE INDEX accounts_email_key ON public.accounts USING btree (email)"
                .to_owned(),
        ),
        is_partial: false,
        key_columns: vec!["email".to_owned()],
    };
    let mut base_table = posts_with(vec![col("email", ColumnType::Text)]);
    base_table.indexes.push(constraint_idx);

    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let plan = diff_schema(
        &[base_table],
        &parsed(vec![want_table], vec![]),
        AUTHORITATIVE,
    );
    assert!(
        plan.changes.iter().any(|c| matches!(
            c,
            SchemaChange::AddIndex { index, .. } if index.name == "idx_posts_email_unique"
        )),
        "authoritative diff must still emit AddIndex for a differently-named unique \
             index (column-set suppression is model-diff-only); got {:?}",
        plan.changes
    );
}

/// A **partial** unique index (`… ON t(email) WHERE …`) enforces uniqueness only
/// for rows matching its predicate, so it does NOT satisfy a model `#[unique]
/// email` (table-wide) — even though its key columns equal `{email}`. The
/// `AddIndex` must still be emitted.
#[test]
fn baseline_partial_unique_index_does_not_satisfy_model_unique() {
    let partial = Index {
        name: "accounts_email_active_key".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some(
            "CREATE UNIQUE INDEX accounts_email_active_key ON accounts (email) WHERE active"
                .to_owned(),
        ),
        is_partial: true,
        key_columns: vec!["email".to_owned()],
    };
    let mut base = posts_with(vec![col("email", ColumnType::Text)]);
    base.indexes.push(partial);
    assert!(
        !baseline_unique_index_covers(&base, &["email".to_owned()]),
        "a partial unique index must NOT satisfy a table-wide #[unique]"
    );

    // End-to-end: the model #[unique] still emits an AddIndex (not suppressed).
    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let plan = diff_schema(&[base], &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    assert!(
        plan.changes.iter().any(|c| matches!(
            c,
            SchemaChange::AddIndex { index, .. } if index.name == "idx_posts_email_unique"
        )),
        "partial baseline unique index must not suppress the model AddIndex; got {:?}",
        plan.changes
    );
}

/// An **expression** unique index (`UNIQUE (lower(email))`) enforces uniqueness of
/// the expression, not the column, so it does NOT satisfy `#[unique] email`.
/// Introspection records it with an EMPTY `key_columns` (its dependency `columns`
/// still names `email`), which must be rejected — the `AddIndex` is emitted.
#[test]
fn baseline_expression_unique_index_does_not_satisfy_model_unique() {
    let expr = Index {
        name: "accounts_lower_email_key".to_owned(),
        // `columns` is the pg_depend dependency set (references `email`)...
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some(
            "CREATE UNIQUE INDEX accounts_lower_email_key ON accounts (lower(email))".to_owned(),
        ),
        is_partial: false,
        // ...but its KEY is an expression, so no plain key columns are recorded.
        key_columns: Vec::new(),
    };
    let mut base = posts_with(vec![col("email", ColumnType::Text)]);
    base.indexes.push(expr);
    assert!(
        !baseline_unique_index_covers(&base, &["email".to_owned()]),
        "an expression unique index (empty key_columns) must NOT satisfy #[unique]"
    );

    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let plan = diff_schema(&[base], &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    assert!(
        plan.changes.iter().any(|c| matches!(
            c,
            SchemaChange::AddIndex { index, .. } if index.name == "idx_posts_email_unique"
        )),
        "expression baseline unique index must not suppress the model AddIndex; got {:?}",
        plan.changes
    );
}

/// Regression guard for the last commit's fix: a plain, FULL, non-partial unique
/// constraint index whose key columns exactly equal the target STILL satisfies the
/// model `#[unique]` (no `AddIndex`). Covers both a `definition`-carrying
/// constraint index (key columns recorded) and a plain `definition`-less unique
/// index (key columns derived from `columns`).
#[test]
fn baseline_full_unique_constraint_index_still_satisfies_model_unique() {
    // (c1) constraint-owned (definition-carrying) unique index, key == [email].
    let constraint = Index {
        name: "accounts_email_key".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some("CREATE UNIQUE INDEX accounts_email_key ON accounts (email)".to_owned()),
        is_partial: false,
        key_columns: vec!["email".to_owned()],
    };
    let mut base = posts_with(vec![col("email", ColumnType::Text)]);
    base.indexes.push(constraint);
    assert!(
        baseline_unique_index_covers(&base, &["email".to_owned()]),
        "a full non-partial unique constraint index over the exact key set must satisfy #[unique]"
    );

    // (c2) plain definition-less unique index: key columns derived from `columns`.
    let plain = Index {
        name: "idx_accounts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    let mut base2 = posts_with(vec![col("email", ColumnType::Text)]);
    base2.indexes.push(plain);
    assert!(
        baseline_unique_index_covers(&base2, &["email".to_owned()]),
        "a plain full unique index must satisfy #[unique] via its columns"
    );
}

/// Retention holds even under `--allow-destructive`: the declarative tool
/// never drops a construct it cannot express.
#[test]
fn model_diff_retains_definition_index_even_with_allow_destructive() {
    let mut base_table = posts_with(vec![col("body", ColumnType::Text)]);
    base_table.indexes.push(expr_index());
    let want = parsed(
        vec![posts_with(vec![col("body", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&[base_table], &want, ALLOW);
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::DropIndex { .. })),
        "--allow-destructive must still retain an unmodellable definition index; got {:?}",
        plan.changes
    );
}

/// Model diff: a baseline `definition` index sharing a NAME with a desired
/// (model-parsed, `definition: None`) index is **retained** — no
/// `DropIndex`/replacement that would clobber the expression/partial index with
/// a plain column index.
#[test]
fn model_diff_retains_definition_index_sharing_name_with_plain_desired() {
    // Baseline: an expression index named `idx_posts_body`.
    let base_expr = Index {
        name: "idx_posts_body".to_owned(),
        columns: vec!["body".to_owned()],
        unique: false,
        definition: Some("CREATE INDEX idx_posts_body ON posts (lower(body))".to_owned()),
        is_partial: false,
        key_columns: Vec::new(),
    };
    let mut base_table = posts_with(vec![col("body", ColumnType::Text)]);
    base_table.indexes.push(base_expr);

    // Desired (model): a plain column index of the SAME name (definition: None).
    let mut want_table = posts_with(vec![col("body", ColumnType::Text)]);
    want_table.indexes.push(Index {
        name: "idx_posts_body".to_owned(),
        columns: vec!["body".to_owned()],
        unique: false,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let plan = diff_schema(
        &[base_table],
        &parsed(vec![want_table], vec![]),
        DEFAULT_OPTS,
    );
    assert!(
        plan.changes.is_empty(),
        "model diff must retain the definition index and emit no drop/replace; got {:?}",
        plan.changes
    );
}

/// A model-parsed unique index over `[email]` on the `posts` table, carrying
/// the parser's conventional name `idx_posts_email_unique` (`definition: None`).
fn desired_posts_email_unique() -> Index {
    Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    }
}

/// Fix 1 (a): a baseline **partial** unique index that happens to carry the
/// model's conventional name (`idx_posts_email_unique`) hits the same-NAME
/// match branch but does NOT provide table-wide coverage. It must NOT suppress
/// the model's `#[unique]` — the full unique `AddIndex` is emitted — while the
/// partial index (definition-carrying) is itself RETAINED (no `DropIndex`).
#[test]
fn model_diff_same_named_partial_unique_does_not_suppress_and_retains_partial() {
    let partial = Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some(
            "CREATE UNIQUE INDEX idx_posts_email_unique ON posts (email) \
                 WHERE email IS NOT NULL"
                .to_owned(),
        ),
        is_partial: true,
        key_columns: vec!["email".to_owned()],
    };
    let mut base = posts_with(vec![col("email", ColumnType::Text)]);
    base.indexes.push(partial);

    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(desired_posts_email_unique());
    let plan = diff_schema(&[base], &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    assert!(
        plan.changes.iter().any(|c| matches!(
            c,
            SchemaChange::AddIndex { index, .. }
                if index.name == "idx_posts_email_unique" && index.definition.is_none()
        )),
        "a same-named PARTIAL unique index must not suppress the model's full \
             #[unique]; got {:?}",
        plan.changes
    );
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::DropIndex { .. })),
        "the retained partial index must not be dropped; got {:?}",
        plan.changes
    );
}

/// Fix 1 (b): a baseline **expression** unique index (empty `key_columns`)
/// carrying the model's conventional name must NOT suppress the model's
/// `#[unique]` — the full unique `AddIndex` is emitted, and the expression
/// index is retained (no `DropIndex`).
#[test]
fn model_diff_same_named_expression_unique_does_not_suppress() {
    let expr = Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some(
            "CREATE UNIQUE INDEX idx_posts_email_unique ON posts (lower(email))".to_owned(),
        ),
        is_partial: false,
        key_columns: Vec::new(),
    };
    let mut base = posts_with(vec![col("email", ColumnType::Text)]);
    base.indexes.push(expr);

    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(desired_posts_email_unique());
    let plan = diff_schema(&[base], &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    assert!(
        plan.changes.iter().any(|c| matches!(
            c,
            SchemaChange::AddIndex { index, .. }
                if index.name == "idx_posts_email_unique" && index.definition.is_none()
        )),
        "a same-named EXPRESSION unique index must not suppress the model's \
             #[unique]; got {:?}",
        plan.changes
    );
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::DropIndex { .. })),
        "the retained expression index must not be dropped; got {:?}",
        plan.changes
    );
}

/// Fix 1 (c) regression guard: a baseline **full plain** unique index
/// (`definition: None`) over exactly the model's key, sharing its name, STILL
/// suppresses the model `#[unique]` — a clean, empty plan (no `AddIndex`, no
/// `DropIndex`).
#[test]
fn model_diff_same_named_full_plain_unique_still_suppresses() {
    let plain_index = Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    let mut base = posts_with(vec![col("email", ColumnType::Text)]);
    base.indexes.push(plain_index);

    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(desired_posts_email_unique());
    let plan = diff_schema(&[base], &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    assert!(
        plan.changes.is_empty(),
        "a same-named FULL plain unique index over the same key must still \
             suppress the model #[unique]; got {:?}",
        plan.changes
    );
}

/// Fix 1 (d): a baseline **full constraint** (definition-carrying) unique index
/// over exactly the model's key, sharing its name, fully covers the model
/// `#[unique]` — so it is retained and the model index is suppressed (empty
/// plan). This exercises the same-NAME branch's "B fully covers → suppress D"
/// path.
#[test]
fn model_diff_same_named_full_constraint_unique_suppresses() {
    let constraint = Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some(
            "CREATE UNIQUE INDEX idx_posts_email_unique ON posts USING btree (email)".to_owned(),
        ),
        is_partial: false,
        key_columns: vec!["email".to_owned()],
    };
    let mut base = posts_with(vec![col("email", ColumnType::Text)]);
    base.indexes.push(constraint);

    let mut want_table = posts_with(vec![col("email", ColumnType::Text)]);
    want_table.indexes.push(desired_posts_email_unique());
    let plan = diff_schema(&[base], &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    assert!(
        plan.changes.is_empty(),
        "a same-named FULL constraint unique index that fully covers the key \
             must suppress the model #[unique] (retained, no add); got {:?}",
        plan.changes
    );
}

/// Introspection diff (`AUTHORITATIVE`, `definitions_authoritative: true`): a
/// baseline-only `definition` index absent from the desired side IS a genuine
/// drop and MUST emit `DropIndex` — this proves doctor's `database-schema-drift`
/// / `pull --dry-run` still catches a dropped expression/partial index.
#[test]
fn authoritative_diff_drops_baseline_only_definition_index() {
    let mut base_table = posts_with(vec![col("body", ColumnType::Text)]);
    base_table.indexes.push(expr_index());
    let want = parsed(
        vec![posts_with(vec![col("body", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&[base_table], &want, AUTHORITATIVE);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::DropIndex {
            table: "posts".to_owned(),
            index: expr_index(),
        }],
        "authoritative introspection diff must report a dropped definition index as drift"
    );
}

#[test]
fn add_check_emitted_but_no_drop_check() {
    let check = CheckConstraint {
        name: Some("posts_body_len".to_owned()),
        expression: "length(body) > 0".to_owned(),
    };
    // desired gains a check → AddCheck.
    let base = vec![posts_with(vec![col("body", ColumnType::Text)])];
    let mut want_table = posts_with(vec![col("body", ColumnType::Text)]);
    want_table.checks.push(check.clone());
    let plan = diff_schema(&base, &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::AddCheck {
            table: "posts".to_owned(),
            check,
        }]
    );

    // baseline-only check → NO change (rule A: never drop a check).
    let mut base_table = posts_with(vec![col("body", ColumnType::Text)]);
    base_table.checks.push(CheckConstraint {
        name: Some("posts_body_len".to_owned()),
        expression: "length(body) > 0".to_owned(),
    });
    let want = parsed(
        vec![posts_with(vec![col("body", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&[base_table], &want, DEFAULT_OPTS);
    assert!(
        plan.is_empty(),
        "baseline-only check must not be dropped: {plan:?}"
    );
}

#[test]
fn new_table_creates() {
    let base: Vec<Table> = vec![];
    let want_table = posts_with(vec![col("body", ColumnType::Text)]);
    let plan = diff_schema(
        &base,
        &parsed(vec![want_table.clone()], vec![]),
        DEFAULT_OPTS,
    );
    assert_eq!(plan.changes, vec![SchemaChange::CreateTable(want_table)]);
}

#[test]
fn missing_table_drops_carrying_baseline() {
    let base_table = posts_with(vec![col("body", ColumnType::Text)]);
    let want = parsed(vec![], vec![]);
    let plan = diff_schema(std::slice::from_ref(&base_table), &want, DEFAULT_OPTS);
    assert_eq!(plan.changes, vec![SchemaChange::DropTable(base_table)]);
}

#[test]
fn key_columns_diff_by_name_not_position() {
    let base = vec![posts_with(vec![
        col("a", ColumnType::Text),
        col("b", ColumnType::Int32),
    ])];
    let want = parsed(
        vec![posts_with(vec![
            col("b", ColumnType::Int32),
            col("a", ColumnType::Text),
        ])],
        vec![],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert!(plan.is_empty(), "reordered columns → no change: {plan:?}");
}

// -- parser-gap conservatism (rules A–E) ---------------------------------

#[test]
fn baseline_enum_check_not_dropped() {
    let mut base_table = posts_with(vec![col("status", ColumnType::Text)]);
    base_table.checks.push(CheckConstraint {
        name: Some("posts_status_check".to_owned()),
        expression: "status IN ('draft','live')".to_owned(),
    });
    // desired (parser output) has no checks.
    let want = parsed(
        vec![posts_with(vec![col("status", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&[base_table], &want, DEFAULT_OPTS);
    assert!(plan.is_empty(), "rule A: enum CHECK not dropped: {plan:?}");
}

#[test]
fn baseline_association_fk_not_dropped() {
    let mut author = col("author_id", ColumnType::Int64);
    author.references = Some(ForeignKey::new("users", "id"));
    let base = vec![posts_with(vec![author])];
    // desired same column, references None (parser can't resolve association FK).
    let want = parsed(
        vec![posts_with(vec![col("author_id", ColumnType::Int64)])],
        vec![],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert!(
        plan.is_empty(),
        "rule B: association FK not dropped: {plan:?}"
    );
}

#[test]
fn baseline_non_convention_default_not_dropped() {
    let mut status = col("status", ColumnType::Text);
    status.default = Some(ColumnDefault::Sql("'draft'".to_owned()));
    let base = vec![posts_with(vec![status])];
    let want = parsed(
        vec![posts_with(vec![col("status", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert!(
        plan.is_empty(),
        "rule C: non-convention default not dropped: {plan:?}"
    );
}

#[test]
fn enum_skipped_column_not_dropped_via_diagnostic() {
    // baseline has an enum-ish `status` column; desired omits it but records a
    // diagnostic for Post.status → pluralize(pascal_to_snake("Post")) == "posts".
    let base = vec![posts_with(vec![col(
        "status",
        ColumnType::Enum {
            variants: vec!["draft".into(), "live".into()],
        },
    )])];
    let want = parsed(
        vec![posts_with(vec![])],
        vec![diag("Post", "posts", "status")],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert!(
        plan.is_empty(),
        "rules D+E: parser-skipped column not dropped: {plan:?}"
    );
}

#[test]
fn custom_table_name_skipped_column_not_dropped_via_diagnostic() {
    // A `#[model(table = "app_users")]` diagnostic carries the resolved table name, not the
    // convention name `users`. Suppression must match on it, or the unmodelled `role`
    // column and its data are dropped under `--allow-destructive`.
    let mut base_table = Table::new("app_users", Backend::Postgres);
    base_table.managed = true;
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    base_table.columns.push(id);
    base_table.primary_key.push("id".to_owned());
    base_table.columns.push(col(
        "role",
        ColumnType::Enum {
            variants: vec!["admin".into(), "member".into()],
        },
    ));

    let mut desired_table = Table::new("app_users", Backend::Postgres);
    desired_table.managed = true;
    let mut did = col("id", ColumnType::Int64);
    did.primary_key = true;
    desired_table.columns.push(did);
    desired_table.primary_key.push("id".to_owned());

    let want = parsed(vec![desired_table], vec![diag("User", "app_users", "role")]);

    // Destructive-allowed: proves the suppression, not the destructive guard,
    // is what keeps the column.
    let plan = diff_schema(&[base_table], &want, ALLOW);
    assert!(
        plan.is_empty(),
        "custom-table diagnostic must suppress the DropColumn: {plan:?}"
    );
}

#[test]
fn drop_still_fires_without_matching_diagnostic() {
    // A genuinely-removed column (no diagnostic) is still a DropColumn — the
    // suppression is exact, not blanket.
    let base = vec![posts_with(vec![col("legacy", ColumnType::Text)])];
    let want = parsed(
        vec![posts_with(vec![])],
        vec![diag("Post", "posts", "something_else")],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(plan.changes.len(), 1);
    assert!(matches!(plan.changes[0], SchemaChange::DropColumn { .. }));
}

#[test]
fn index_on_diagnostic_skipped_column_is_not_dropped() {
    // The parser skips the enum `status` field, so desired omits both the column and its
    // UNIQUE index. The `DropIndex` must be suppressed like the `DropColumn`, or the
    // retained column loses its uniqueness.
    let mut base_table = posts_with(vec![col(
        "status",
        ColumnType::Enum {
            variants: vec!["draft".into(), "live".into()],
        },
    )]);
    base_table.indexes.push(Index {
        name: "idx_posts_status".to_owned(),
        columns: vec!["status".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let want = parsed(
        vec![posts_with(vec![])],
        vec![diag("Post", "posts", "status")],
    );
    let plan = diff_schema(&[base_table], &want, DEFAULT_OPTS);
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::DropIndex { .. })),
        "index on a parser-skipped column must not be dropped: {plan:?}"
    );
    assert!(
        plan.is_empty(),
        "column and its index both suppressed → empty plan: {plan:?}"
    );
}

#[test]
fn index_on_normal_column_still_dropped() {
    // Control: an ordinary removed index (no diagnostic) still drops — the
    // suppression is exact, not blanket.
    let idx = Index {
        name: "idx_posts_body".to_owned(),
        columns: vec!["body".to_owned()],
        unique: false,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    let mut base_table = posts_with(vec![col("body", ColumnType::Text)]);
    base_table.indexes.push(idx.clone());
    let want = parsed(
        vec![posts_with(vec![col("body", ColumnType::Text)])],
        vec![],
    );
    let plan = diff_schema(&[base_table], &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::DropIndex {
            table: "posts".to_owned(),
            index: idx,
        }]
    );
}

#[test]
fn composite_index_touching_skipped_column_is_not_dropped() {
    // If any column of an index is parser-skipped, its drop is suppressed: the parser
    // cannot say the index was removed, and dropping it loses the multi-column uniqueness.
    let mut base_table = posts_with(vec![
        col("author_id", ColumnType::Int64),
        col(
            "status",
            ColumnType::Enum {
                variants: vec!["draft".into(), "live".into()],
            },
        ),
    ]);
    base_table.indexes.push(Index {
        name: "idx_posts_author_status".to_owned(),
        columns: vec!["author_id".to_owned(), "status".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    // desired retains `author_id` but the enum `status` is skipped (diagnostic),
    // so the parser never sees the composite index either.
    let want = parsed(
        vec![posts_with(vec![col("author_id", ColumnType::Int64)])],
        vec![diag("Post", "posts", "status")],
    );
    let plan = diff_schema(&[base_table], &want, DEFAULT_OPTS);
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::DropIndex { .. })),
        "composite index touching a skipped column must not be dropped: {plan:?}"
    );
}

#[test]
fn create_table_with_diagnostic_skipped_field_is_refused() {
    // A new table whose model has a skipped enum field parses without that column.
    // CREATE TABLE from it would miss a column the model queries, so the diff emits the
    // refused marker and `guard_plan` rejects it with no override.
    let mut new_table = Table::new("events", Backend::Postgres);
    new_table.managed = true;
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    new_table.columns.push(id);
    new_table.primary_key.push("id".to_owned());
    // The `kind` enum field is skipped by the parser → not a column, only a diag.
    let want = parsed(vec![new_table], vec![diag("Event", "events", "kind")]);
    let plan = diff_schema(&[], &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::CreateTableBlockedBySkippedField {
            table: "events".to_owned(),
            fields: vec!["kind".to_owned()],
        }],
        "a diagnostic-skipped new table must not emit CREATE TABLE: {plan:?}"
    );
    match guard_plan(&plan, DEFAULT_OPTS) {
        Err(DiffError::CreateTableWithSkippedField { table, fields }) => {
            assert_eq!(table, "events");
            assert_eq!(fields, vec!["kind".to_owned()]);
        }
        other => panic!("expected CreateTableWithSkippedField refusal, got {other:?}"),
    }
    // No override — even --allow-destructive refuses (incomplete DDL, not lossy).
    assert!(matches!(
        guard_plan(&plan, ALLOW),
        Err(DiffError::CreateTableWithSkippedField { .. })
    ));
    let msg = guard_plan(&plan, DEFAULT_OPTS).unwrap_err().to_string();
    assert!(
        msg.contains("events") && msg.contains("kind"),
        "refusal message names table + field: {msg}"
    );
}

#[test]
fn create_table_without_diagnostics_is_allowed() {
    // Control: a clean new managed table (no skipped fields) still emits
    // CREATE TABLE and passes the guard.
    let new_table = posts_ref_table("events", col("title", ColumnType::Text));
    let want = parsed(vec![new_table.clone()], vec![]);
    let plan = diff_schema(&[], &want, DEFAULT_OPTS);
    assert_eq!(plan.changes, vec![SchemaChange::CreateTable(new_table)]);
    assert!(
        guard_plan(&plan, DEFAULT_OPTS).is_ok(),
        "a clean new table is emittable"
    );
}

#[test]
fn add_fk_to_preexisting_column_is_refused() {
    // `author_id` is in the baseline with `references: None` (the parser cannot see a
    // `#[belongs_to]` FK) and gains an explicit `#[references]`. The DB may already hold
    // `posts_author_id_fkey`, so `ADD CONSTRAINT` could collide: emit the refused marker.
    let base = vec![posts_with(vec![col("author_id", ColumnType::Int64)])];
    let mut author = col("author_id", ColumnType::Int64);
    author.references = Some(ForeignKey::new("users", "id"));
    let want = parsed(vec![posts_with(vec![author])], vec![]);
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::AddForeignKeyToExistingColumn {
            table: "posts".to_owned(),
            column: "author_id".to_owned(),
        }],
        "an FK added to a pre-existing column is the refused marker, never an AddForeignKey: \
             {plan:?}"
    );
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::AddForeignKey { .. })),
        "must never emit an AddForeignKey on a pre-existing column"
    );

    // The guard refuses it — with no override (the SQL may be unappliable).
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    assert!(
        matches!(err, DiffError::AddForeignKeyToPreexistingColumn { .. }),
        "guard refuses the pre-existing-column FK add: {err:?}"
    );
    assert!(
        err.to_string().contains("posts_author_id_fkey"),
        "the error explains the constraint-name collision: {err}"
    );
    // --allow-destructive does NOT override it (no safe way to skip a duplicate).
    assert!(matches!(
        guard_plan(&plan, ALLOW).unwrap_err(),
        DiffError::AddForeignKeyToPreexistingColumn { .. }
    ));
}

#[test]
fn add_fk_on_new_column_is_allowed() {
    // Control: a new FK column has no constraint to collide with. Its `REFERENCES` renders
    // inline in `ADD COLUMN`, not as a separate `AddForeignKey`.
    let base = vec![posts_with(vec![])];
    let mut author = col("author_id", ColumnType::Int64);
    author.nullable = true;
    author.references = Some(ForeignKey::new("users", "id"));
    let want = parsed(vec![posts_with(vec![author.clone()])], vec![]);
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::AddColumn {
            table: "posts".to_owned(),
            column: author,
        }],
        "a new FK column is a plain AddColumn, not a refused marker: {plan:?}"
    );
    guard_plan(&plan, DEFAULT_OPTS).expect("a new FK column is emittable");
    let up = emit_up_sql(&plan).expect("emit up");
    assert!(
        up.contains("ADD COLUMN author_id BIGINT NULL REFERENCES users(id)"),
        "the new FK column emits its inline REFERENCES: {up}"
    );
}

#[test]
fn fk_retarget_is_a_refused_marker_not_a_duplicate_add() {
    // Retargeting an explicit FK as a plain `AddForeignKey` would add
    // `posts_author_id_fkey` a second time and collide with the baseline constraint.
    let mut base_author = col("author_id", ColumnType::Int64);
    base_author.references = Some(ForeignKey::new("users", "id"));
    let base = vec![posts_with(vec![base_author])];

    let mut want_author = col("author_id", ColumnType::Int64);
    want_author.references = Some(ForeignKey::new("accounts", "id"));
    let want = parsed(vec![posts_with(vec![want_author])], vec![]);

    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::ForeignKeyChange {
            table: "posts".to_owned(),
            column: "author_id".to_owned(),
            from: "users(id)".to_owned(),
            to: "accounts(id)".to_owned(),
        }],
        "an FK retarget is the refused marker, not an AddForeignKey: {plan:?}"
    );
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::AddForeignKey { .. })),
        "must never emit a duplicate AddForeignKey on retarget"
    );

    // The guard refuses it — with no override, like a PK change.
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    assert!(
        matches!(err, DiffError::ForeignKeyChange { .. }),
        "guard refuses the retarget: {err:?}"
    );
    assert!(
        err.to_string().contains("posts_author_id_fkey"),
        "the error explains the constraint-name collision: {err}"
    );
    // --allow-destructive does NOT override it (no safe drop+recreate).
    assert!(matches!(
        guard_plan(&plan, ALLOW).unwrap_err(),
        DiffError::ForeignKeyChange { .. }
    ));
}

#[test]
fn fk_unchanged_target_is_no_change() {
    // Same explicit FK on both sides → nothing to do (not a retarget marker).
    let mut base_author = col("author_id", ColumnType::Int64);
    base_author.references = Some(ForeignKey::new("users", "id"));
    let mut want_author = col("author_id", ColumnType::Int64);
    want_author.references = Some(ForeignKey::new("users", "id"));
    let plan = diff_schema(
        &[posts_with(vec![base_author])],
        &parsed(vec![posts_with(vec![want_author])], vec![]),
        DEFAULT_OPTS,
    );
    assert!(plan.is_empty(), "unchanged FK → empty plan: {plan:?}");
}

#[test]
fn colliding_over_long_fk_names_get_distinct_bounded_names() {
    // Two `{table}_{column}_fkey` names sharing their first 63 bytes would collide under
    // plain PG truncation. The bounded scheme appends a hash of the full name, so both get
    // distinct valid names and the plan is accepted.
    let long_table = "a".repeat(60); // {table}_{col}_fkey is well over 63 bytes.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::AddForeignKey {
                table: long_table.clone(),
                column: "author_id".to_owned(),
                foreign_key: ForeignKey::new("users", "id"),
            },
            SchemaChange::AddForeignKey {
                table: long_table.clone(),
                column: "editor_id".to_owned(),
                foreign_key: ForeignKey::new("users", "id"),
            },
        ],
    };
    guard_plan(&plan, DEFAULT_OPTS).expect("distinct bounded FK names are no longer refused");

    let author = bounded_pg_identifier(&format!("{long_table}_author_id_fkey"));
    let editor = bounded_pg_identifier(&format!("{long_table}_editor_id_fkey"));
    assert!(
        author.len() <= PG_MAX_IDENTIFIER_BYTES && editor.len() <= PG_MAX_IDENTIFIER_BYTES,
        "both bounded names fit the limit: {author} / {editor}"
    );
    assert_ne!(
        author, editor,
        "the hash suffix keeps the two colliding-prefix names distinct"
    );

    let up = emit_up_sql(&plan).expect("emit up");
    assert!(up.contains(&format!("ADD CONSTRAINT {author} ")), "{up}");
    assert!(up.contains(&format!("ADD CONSTRAINT {editor} ")), "{up}");
}

#[test]
fn normal_length_fk_names_are_allowed() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddForeignKey {
            table: "posts".to_owned(),
            column: "author_id".to_owned(),
            foreign_key: ForeignKey::new("users", "id"),
        }],
    };
    assert!(
        guard_plan(&plan, DEFAULT_OPTS).is_ok(),
        "normal-length FK names must not be refused"
    );
}

#[test]
fn over_long_index_name_is_refused() {
    // Generated index names emitted as top-level `CREATE INDEX` hit the same 63-byte limit.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddIndex {
            table: "posts".to_owned(),
            index: Index {
                name: format!("idx_{}", "x".repeat(70)),
                columns: vec!["body".to_owned()],
                unique: false,
                definition: None,
                is_partial: false,
                key_columns: Vec::new(),
            },
        }],
    };
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    assert!(
        matches!(err, DiffError::GeneratedIdentifierTooLong { .. }),
        "over-long index name is refused: {err:?}"
    );
}

#[test]
fn over_long_generated_name_is_allowed_on_sqlite() {
    // SQLite has no comparable identifier limit, so the check is Postgres-only.
    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![SchemaChange::AddIndex {
            table: "posts".to_owned(),
            index: Index {
                name: format!("idx_{}", "x".repeat(70)),
                columns: vec!["body".to_owned()],
                unique: false,
                definition: None,
                is_partial: false,
                key_columns: Vec::new(),
            },
        }],
    };
    assert!(
        guard_plan(&plan, DEFAULT_OPTS).is_ok(),
        "the 63-byte guard is Postgres-only"
    );
}

#[test]
fn duplicate_generated_index_names_are_refused() {
    // `#[unique] foo` and a field named `foo_unique` both yield `idx_<table>_foo_unique`.
    // The name fits 63 bytes, but PG rejects the second `CREATE INDEX` as a duplicate.
    let dup = "idx_posts_foo_unique".to_owned();
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::AddIndex {
                table: "posts".to_owned(),
                index: Index {
                    name: dup.clone(),
                    columns: vec!["foo".to_owned()],
                    unique: true,
                    definition: None,
                    is_partial: false,
                    key_columns: Vec::new(),
                },
            },
            SchemaChange::AddIndex {
                table: "posts".to_owned(),
                index: Index {
                    name: dup.clone(),
                    columns: vec!["foo_unique".to_owned()],
                    unique: false,
                    definition: None,
                    is_partial: false,
                    key_columns: Vec::new(),
                },
            },
        ],
    };
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    assert!(
        matches!(err, DiffError::GeneratedIdentifierTooLong { .. }),
        "an exact-duplicate generated index name is refused: {err:?}"
    );
    assert!(
        err.to_string().contains(&dup),
        "the error names the duplicated identifier: {err}"
    );
    // No override — the SQL is unappliable, not merely lossy.
    assert!(matches!(
        guard_plan(&plan, ALLOW).unwrap_err(),
        DiffError::GeneratedIdentifierTooLong { .. }
    ));
}

#[test]
fn duplicate_generated_names_on_create_table_are_refused() {
    // The same collision emitted inline on a brand-new table's `CREATE TABLE`
    // (both indexes live on `table.indexes`) is likewise refused.
    let dup = "idx_posts_foo_unique".to_owned();
    let mut table = posts_with(vec![
        col("foo", ColumnType::Text),
        col("foo_unique", ColumnType::Text),
    ]);
    table.indexes = vec![
        Index {
            name: dup.clone(),
            columns: vec!["foo".to_owned()],
            unique: true,
            definition: None,
            is_partial: false,
            key_columns: Vec::new(),
        },
        Index {
            name: dup.clone(),
            columns: vec!["foo_unique".to_owned()],
            unique: false,
            definition: None,
            is_partial: false,
            key_columns: Vec::new(),
        },
    ];
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::CreateTable(table)],
    };
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    assert!(
        matches!(err, DiffError::GeneratedIdentifierTooLong { .. }),
        "duplicate inline index names on CREATE TABLE are refused: {err:?}"
    );
    assert!(err.to_string().contains(&dup), "names the duplicate: {err}");
}

#[test]
fn distinct_index_names_are_allowed() {
    // Control: two legitimately-distinct index names (both well under 63 bytes)
    // must not be treated as a collision.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::AddIndex {
                table: "posts".to_owned(),
                index: Index {
                    name: "idx_posts_foo".to_owned(),
                    columns: vec!["foo".to_owned()],
                    unique: false,
                    definition: None,
                    is_partial: false,
                    key_columns: Vec::new(),
                },
            },
            SchemaChange::AddIndex {
                table: "posts".to_owned(),
                index: Index {
                    name: "idx_posts_bar".to_owned(),
                    columns: vec!["bar".to_owned()],
                    unique: false,
                    definition: None,
                    is_partial: false,
                    key_columns: Vec::new(),
                },
            },
        ],
    };
    assert!(
        guard_plan(&plan, DEFAULT_OPTS).is_ok(),
        "distinct index names must not be refused as a collision"
    );
}

#[test]
fn unique_index_add_on_existing_column_is_refused() {
    // `CREATE UNIQUE INDEX` on a pre-existing column fails if existing rows hold duplicates.
    // The engine cannot dedup offline, so it refuses with no override.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddIndex {
            table: "posts".to_owned(),
            index: Index {
                name: "idx_posts_email_unique".to_owned(),
                columns: vec!["email".to_owned()],
                unique: true,
                definition: None,
                is_partial: false,
                key_columns: Vec::new(),
            },
        }],
    };
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    assert!(
        matches!(err, DiffError::UniqueIndexRequiresDedup { .. }),
        "a unique index on a pre-existing column is refused: {err:?}"
    );
    assert!(
        err.to_string().contains("idx_posts_email_unique") && err.to_string().contains("posts"),
        "the error names the index and table: {err}"
    );
    // No override — the SQL is unappliable, not merely lossy.
    assert!(
        matches!(
            guard_plan(&plan, ALLOW).unwrap_err(),
            DiffError::UniqueIndexRequiresDedup { .. }
        ),
        "--allow-destructive does not override an unappliable unique-index add"
    );
}

#[test]
fn unique_index_add_on_new_column_is_allowed() {
    // Every existing row is NULL in the new nullable column, and Postgres treats NULLs as
    // distinct in a unique index, so `CREATE UNIQUE INDEX` cannot conflict.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::AddColumn {
                table: "posts".to_owned(),
                column: {
                    let mut c = col("email", ColumnType::Text);
                    c.nullable = true;
                    c
                },
            },
            SchemaChange::AddIndex {
                table: "posts".to_owned(),
                index: Index {
                    name: "idx_posts_email_unique".to_owned(),
                    columns: vec!["email".to_owned()],
                    unique: true,
                    definition: None,
                    is_partial: false,
                    key_columns: Vec::new(),
                },
            },
        ],
    };
    assert!(
        guard_plan(&plan, DEFAULT_OPTS).is_ok(),
        "a unique index on a newly-added column must not be refused"
    );
}

#[test]
fn unique_index_on_new_table_is_allowed() {
    // A unique index on a new table rides inline on `CreateTable` over an empty table, never
    // as a top-level `AddIndex`.
    let mut table = posts_with(vec![col("email", ColumnType::Text)]);
    table.indexes = vec![Index {
        name: "idx_posts_email_unique".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    }];
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::CreateTable(table)],
    };
    assert!(
        guard_plan(&plan, DEFAULT_OPTS).is_ok(),
        "a unique index on a brand-new table must not be refused"
    );
}

#[test]
fn non_unique_index_add_on_existing_column_still_allowed() {
    // Control: a plain (non-unique) index on a pre-existing column is always
    // appliable and must still emit.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddIndex {
            table: "posts".to_owned(),
            index: Index {
                name: "idx_posts_email".to_owned(),
                columns: vec!["email".to_owned()],
                unique: false,
                definition: None,
                is_partial: false,
                key_columns: Vec::new(),
            },
        }],
    };
    assert!(
        guard_plan(&plan, DEFAULT_OPTS).is_ok(),
        "a non-unique index on a pre-existing column must not be refused"
    );
}

// -- guards --------------------------------------------------------------

fn drop_column_plan() -> MigrationPlan {
    MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::DropColumn {
            table: "users".to_owned(),
            column: col("nickname", ColumnType::Text),
        }],
    }
}

#[test]
fn drop_column_refused_without_flag() {
    let err = guard_plan(&drop_column_plan(), DEFAULT_OPTS).unwrap_err();
    match err {
        DiffError::Destructive { summary, ops } => {
            assert!(
                summary.contains("users.nickname"),
                "names the column: {summary}"
            );
            assert_eq!(
                ops,
                vec![DestructiveOp::Column {
                    table: "users".to_owned(),
                    column: "nickname".to_owned(),
                }]
            );
        }
        other => panic!("expected Destructive, got {other:?}"),
    }
}

#[test]
fn drop_column_allowed_with_flag() {
    assert!(guard_plan(&drop_column_plan(), ALLOW).is_ok());
}

#[test]
fn drop_table_refused_then_allowed() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::DropTable(posts_with(vec![]))],
    };
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    assert!(matches!(err, DiffError::Destructive { .. }));
    assert!(guard_plan(&plan, ALLOW).is_ok());
}

#[test]
fn possible_rename_refused() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::DropColumn {
                table: "users".to_owned(),
                column: col("nickname", ColumnType::Text),
            },
            SchemaChange::AddColumn {
                table: "users".to_owned(),
                column: col("handle", ColumnType::Text),
            },
        ],
    };
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    match err {
        DiffError::PossibleRename {
            table,
            dropped,
            added,
        } => {
            assert_eq!(table, "users");
            assert_eq!(dropped, vec!["nickname".to_owned()]);
            assert_eq!(added, vec!["handle".to_owned()]);
            assert!(
                err_message_mentions_renamed_from(&DiffError::PossibleRename {
                    table: "users".to_owned(),
                    dropped: vec!["nickname".to_owned()],
                    added: vec!["handle".to_owned()],
                }),
                "message mentions #[renamed_from]"
            );
        }
        other => panic!("expected PossibleRename, got {other:?}"),
    }
}

fn err_message_mentions_renamed_from(err: &DiffError) -> bool {
    err.to_string().contains("#[renamed_from]")
}

#[test]
fn possible_rename_overridden_by_allow_destructive() {
    // `handle` is nullable, so the add is appliable on its own. This isolates the rename
    // override from the required-column guard
    // (`add_not_null_column_without_default_is_refused`).
    let mut handle = col("handle", ColumnType::Text);
    handle.nullable = true;
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::DropColumn {
                table: "users".to_owned(),
                column: col("nickname", ColumnType::Text),
            },
            SchemaChange::AddColumn {
                table: "users".to_owned(),
                column: handle,
            },
        ],
    };
    assert!(guard_plan(&plan, ALLOW).is_ok());
}

#[test]
fn primary_key_change_refused() {
    // PK ["id"] → ["uuid_id"] on a both-present managed table.
    let base = vec![posts_with(vec![])];
    let mut want_table = Table::new("posts", Backend::Postgres);
    let mut uuid_id = col("uuid_id", ColumnType::Uuid);
    uuid_id.primary_key = true;
    want_table.primary_key.push("uuid_id".to_owned());
    want_table.columns.push(uuid_id);
    let plan = diff_schema(&base, &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    assert_eq!(
        plan.changes,
        vec![SchemaChange::PrimaryKeyChange {
            table: "posts".to_owned(),
        }]
    );
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    assert!(matches!(err, DiffError::PrimaryKeyChange { .. }));
    // No override — even --allow-destructive refuses.
    let err = guard_plan(&plan, ALLOW).unwrap_err();
    assert!(matches!(err, DiffError::PrimaryKeyChange { .. }));
}

// -- managed scoping -----------------------------------------------------

#[test]
fn unmanaged_desired_table_not_created() {
    let mut t = posts_with(vec![]);
    t.managed = false;
    let plan = diff_schema(&[], &parsed(vec![t], vec![]), DEFAULT_OPTS);
    assert!(
        plan.is_empty(),
        "unmanaged desired table not created: {plan:?}"
    );
}

#[test]
fn unmanaged_baseline_table_not_dropped() {
    let mut t = posts_with(vec![]);
    t.managed = false;
    let plan = diff_schema(&[t], &parsed(vec![], vec![]), DEFAULT_OPTS);
    assert!(
        plan.is_empty(),
        "unmanaged baseline table not dropped: {plan:?}"
    );
}

// -- SQL emission --------------------------------------------------------

fn in_schema(mut t: Table, schema: &str) -> Table {
    t.schema = Some(schema.to_owned());
    t
}

#[test]
fn create_table_in_a_schema_creates_the_schema_first() {
    let t = in_schema(posts_with(vec![col("body", ColumnType::Text)]), "blog");
    let plan = diff_schema(&[], &parsed(vec![t], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    let schema_at = up.find("CREATE SCHEMA IF NOT EXISTS blog;").expect(&up);
    let table_at = up.find("CREATE TABLE blog.posts (").expect(&up);
    assert!(schema_at < table_at, "schema before table: {up}");
}

#[test]
fn two_tables_in_one_schema_create_it_once() {
    let a = in_schema(posts_with(vec![]), "blog");
    let mut b = in_schema(posts_with(vec![]), "blog");
    b.name = "tags".to_owned();
    let plan = diff_schema(&[], &parsed(vec![a, b], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    assert_eq!(up.matches("CREATE SCHEMA IF NOT EXISTS blog;").count(), 1);
}

#[test]
fn default_schema_table_emits_no_schema_statement() {
    let plan = diff_schema(&[], &parsed(vec![posts_with(vec![])], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    assert!(!up.contains("SCHEMA"), "{up}");
    assert!(up.contains("CREATE TABLE posts ("), "{up}");
}

#[test]
fn create_table_in_a_schema_qualifies_its_indexes_and_drop() {
    let mut t = in_schema(posts_with(vec![col("slug", ColumnType::Text)]), "blog");
    t.indexes
        .push(Index::new("idx_posts_slug", vec!["slug".to_owned()], false));
    let plan = diff_schema(&[], &parsed(vec![t], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("INDEX idx_posts_slug ON blog.posts (slug);"),
        "{up}"
    );
    let down = emit_down_sql(&plan).expect("emit");
    assert!(down.contains("DROP TABLE blog.posts;"), "{down}");
    assert!(!down.contains("DROP SCHEMA"), "the schema stays: {down}");
}

#[test]
fn alters_on_a_schema_table_are_qualified() {
    let base = in_schema(posts_with(vec![col("slug", ColumnType::Text)]), "blog");
    let want = in_schema(
        posts_with(vec![
            col("slug", ColumnType::Text),
            col("body", ColumnType::Text),
        ]),
        "blog",
    );
    let plan = diff_schema(&[base], &parsed(vec![want], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE blog.posts ADD COLUMN body"),
        "{up}"
    );
    assert!(!up.contains("CREATE SCHEMA"), "table exists already: {up}");
}

#[test]
fn index_drop_on_a_schema_table_names_the_schema() {
    let mut base = in_schema(posts_with(vec![col("slug", ColumnType::Text)]), "blog");
    base.indexes
        .push(Index::new("idx_posts_slug", vec!["slug".to_owned()], false));
    let want = in_schema(posts_with(vec![col("slug", ColumnType::Text)]), "blog");
    let plan = diff_schema(&[base], &parsed(vec![want], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    assert!(up.contains("DROP INDEX blog.idx_posts_slug;"), "{up}");
}

#[test]
fn fk_constraint_name_on_a_schema_table_has_no_dot() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddForeignKey {
            table: "blog.posts".to_owned(),
            column: "user_id".to_owned(),
            foreign_key: ForeignKey::new("users", "id"),
        }],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE blog.posts ADD CONSTRAINT posts_user_id_fkey"),
        "{up}"
    );
    let down = emit_down_sql(&plan).expect("emit");
    assert!(
        down.contains("DROP CONSTRAINT posts_user_id_fkey"),
        "{down}"
    );
}

#[test]
fn a_foreign_key_to_a_schema_table_names_the_schema() {
    let mut parent = in_schema(posts_with(vec![]), "blog");
    parent.name = "authors".to_owned();
    let mut fk_col = col("author_id", ColumnType::Int64);
    fk_col.references = Some(ForeignKey::new("authors", "id"));
    let child = in_schema(posts_with(vec![fk_col.clone()]), "blog");
    let plan = diff_schema(
        &[],
        &parsed(vec![parent.clone(), child], vec![]),
        DEFAULT_OPTS,
    );
    let up = emit_up_sql(&plan).expect("emit");
    assert!(up.contains("REFERENCES blog.authors(id)"), "{up}");

    // An added column gets the same treatment.
    let base = in_schema(posts_with(vec![]), "blog");
    let want = in_schema(posts_with(vec![fk_col]), "blog");
    let plan = diff_schema(
        &[parent.clone(), base],
        &parsed(vec![parent, want], vec![]),
        DEFAULT_OPTS,
    );
    let up = emit_up_sql(&plan).expect("emit");
    assert!(up.contains("REFERENCES blog.authors(id)"), "{up}");
}

#[test]
fn a_foreign_key_to_a_default_schema_table_stays_bare() {
    let parent = {
        let mut t = posts_with(vec![]);
        t.name = "authors".to_owned();
        t
    };
    let mut fk_col = col("author_id", ColumnType::Int64);
    fk_col.references = Some(ForeignKey::new("authors", "id"));
    let child = in_schema(posts_with(vec![fk_col]), "blog");
    let plan = diff_schema(&[], &parsed(vec![parent, child], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    assert!(up.contains("REFERENCES authors(id)"), "{up}");
}

#[test]
fn rename_in_a_schema_writes_valid_up_and_down_sql() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::RenameTable {
            from: "blog.posts".to_owned(),
            to: "articles".to_owned(),
        }],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE blog.posts RENAME TO articles;"),
        "{up}"
    );
    let down = emit_down_sql(&plan).expect("emit");
    assert!(
        down.contains("ALTER TABLE blog.articles RENAME TO posts;"),
        "{down}"
    );
}

#[test]
fn add_foreign_key_target_in_a_schema_is_qualified() {
    let mut base = in_schema(
        posts_with(vec![col("author_id", ColumnType::Int64)]),
        "blog",
    );
    base.managed = true;
    let mut parent = in_schema(posts_with(vec![]), "blog");
    parent.name = "authors".to_owned();
    let mut want_col = col("author_id", ColumnType::Int64);
    want_col.references = Some(ForeignKey::new("authors", "id"));
    let want = in_schema(posts_with(vec![want_col]), "blog");
    let plan = diff_schema(
        &[base, parent.clone()],
        &parsed(vec![want, parent], vec![]),
        DEFAULT_OPTS,
    );
    // The diff refuses an FK on an existing column; the emitter is what
    // matters, so also check a hand-built change.
    let _ = plan;
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddForeignKey {
            table: "blog.posts".to_owned(),
            column: "author_id".to_owned(),
            foreign_key: ForeignKey::new("blog.authors", "id"),
        }],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(up.contains("REFERENCES blog.authors(id)"), "{up}");
}

#[test]
fn a_schema_named_public_is_the_default_schema() {
    let base = posts_with(vec![]);
    let want = in_schema(posts_with(vec![]), "public");
    let plan = diff_schema(&[base], &parsed(vec![want], vec![]), DEFAULT_OPTS);
    assert!(plan.is_empty(), "{:?}", plan.changes);
}

#[test]
fn an_unsafe_schema_name_in_a_snapshot_is_refused() {
    let want = in_schema(posts_with(vec![]), "x; DROP TABLE y");
    let plan = diff_schema(&[], &parsed(vec![want], vec![]), DEFAULT_OPTS);
    assert!(guard_plan(&plan, DEFAULT_OPTS).is_err());
}

#[test]
fn new_tables_in_a_schema_are_created_parent_first() {
    // `campaigns` sorts before `users`, but it references `users`.
    let users = in_schema(
        {
            let mut t = posts_with(vec![]);
            t.name = "users".to_owned();
            t
        },
        "blog",
    );
    let mut fk = col("user_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new("users", "id"));
    let mut campaigns = in_schema(posts_with(vec![fk]), "blog");
    campaigns.name = "campaigns".to_owned();
    let plan = diff_schema(&[], &parsed(vec![campaigns, users], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    let users_at = up.find("CREATE TABLE blog.users").expect(&up);
    let campaigns_at = up.find("CREATE TABLE blog.campaigns").expect(&up);
    assert!(users_at < campaigns_at, "{up}");
}

#[test]
fn dropping_a_schema_table_names_the_schema() {
    let base = in_schema(posts_with(vec![]), "blog");
    let plan = diff_schema(&[base], &parsed(vec![], vec![]), ALLOW);
    let up = emit_up_sql(&plan).expect("emit");
    assert!(up.contains("DROP TABLE blog.posts;"), "{up}");
}

#[test]
fn rollback_of_a_dropped_schema_table_keeps_the_fk_schema() {
    let mut parent = in_schema(posts_with(vec![]), "blog");
    parent.name = "authors".to_owned();
    let mut fk = col("author_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new("authors", "id"));
    let child = in_schema(posts_with(vec![fk.clone()]), "blog");
    let plan = diff_schema(
        &[parent.clone(), child],
        &parsed(vec![parent.clone()], vec![]),
        ALLOW,
    );
    let down = emit_down_sql(&plan).expect("emit");
    assert!(down.contains("REFERENCES blog.authors(id)"), "{down}");

    let base = in_schema(posts_with(vec![fk]), "blog");
    let want = in_schema(posts_with(vec![]), "blog");
    let plan = diff_schema(
        &[parent.clone(), base],
        &parsed(vec![parent, want], vec![]),
        ALLOW,
    );
    let down = emit_down_sql(&plan).expect("emit");
    assert!(down.contains("REFERENCES blog.authors(id)"), "{down}");
}

#[test]
fn a_reserved_schema_name_in_a_snapshot_is_refused() {
    let want = in_schema(posts_with(vec![]), "order");
    let plan = diff_schema(&[], &parsed(vec![want], vec![]), DEFAULT_OPTS);
    assert!(guard_plan(&plan, DEFAULT_OPTS).is_err());
}

#[test]
fn schema_tables_are_dropped_child_first() {
    let mut authors = in_schema(posts_with(vec![]), "blog");
    authors.name = "authors".to_owned();
    let mut fk = col("author_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new("authors", "id"));
    let posts = in_schema(posts_with(vec![fk]), "blog");
    let plan = diff_schema(&[authors, posts], &parsed(vec![], vec![]), ALLOW);
    let up = emit_up_sql(&plan).expect("emit");
    let posts_at = up.find("DROP TABLE blog.posts;").expect(&up);
    let authors_at = up.find("DROP TABLE blog.authors;").expect(&up);
    assert!(posts_at < authors_at, "{up}");
}

#[test]
fn rollback_restores_a_retained_index_on_a_schema_table() {
    let mut baseline = in_schema(posts_with(vec![col("email", ColumnType::Text)]), "blog");
    baseline.indexes.push(Index {
        name: "posts_email_key".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some("CREATE UNIQUE INDEX posts_email_key ON blog.posts (email)".to_owned()),
        is_partial: false,
        key_columns: Vec::new(),
    });
    let desired = in_schema(posts_with(vec![col("keep", ColumnType::Text)]), "blog");
    let plan = diff_schema(
        std::slice::from_ref(&baseline),
        &parsed(vec![desired.clone()], vec![]),
        ALLOW,
    );
    let ctx = SchemaContext::from_tables(
        std::slice::from_ref(&desired),
        std::slice::from_ref(&baseline),
    );
    let down = emit_down_sql_with_context(&plan, &ctx).expect("emit down");
    assert!(
        down.contains("CREATE UNIQUE INDEX posts_email_key ON blog.posts (email)"),
        "{down}"
    );
}

#[test]
fn an_fk_to_an_external_table_adds_no_create_order_edge() {
    // `blog.posts` -> external `auth.users`; public `users` -> `blog.posts`.
    let mut fk_ext = col("owner_id", ColumnType::Int64);
    fk_ext.references = Some(ForeignKey::new("auth.users", "id"));
    let posts = in_schema(posts_with(vec![fk_ext]), "blog");
    let mut fk_posts = col("post_id", ColumnType::Int64);
    fk_posts.references = Some(ForeignKey::new("posts", "id"));
    let mut users = posts_with(vec![fk_posts]);
    users.name = "users".to_owned();
    let plan = diff_schema(&[], &parsed(vec![posts, users], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("no false cycle");
    let posts_at = up.find("CREATE TABLE blog.posts").expect(&up);
    let users_at = up.find("CREATE TABLE users").expect(&up);
    assert!(posts_at < users_at, "{up}");
}

#[test]
fn dropping_a_table_with_a_qualified_inbound_fk_is_refused() {
    // public `posts` references `blog.authors` by an explicit qualified target.
    let mut authors = in_schema(posts_with(vec![]), "blog");
    authors.name = "authors".to_owned();
    let mut fk = col("author_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new("blog.authors", "id"));
    let posts = posts_with(vec![fk]);
    let plan = diff_schema(
        &[authors, posts.clone()],
        &parsed(vec![posts], vec![]),
        ALLOW,
    );
    assert!(guard_plan(&plan, ALLOW).is_err(), "{:?}", plan.changes);
}

#[test]
fn dropping_a_table_with_a_same_schema_bare_inbound_fk_is_refused() {
    // Introspection spells a same-schema FK target bare.
    let mut authors = in_schema(posts_with(vec![]), "blog");
    authors.name = "authors".to_owned();
    let mut fk = col("author_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new("authors", "id"));
    let posts = in_schema(posts_with(vec![fk]), "blog");
    let plan = diff_schema(
        &[authors, posts.clone()],
        &parsed(vec![posts], vec![]),
        ALLOW,
    );
    assert!(guard_plan(&plan, ALLOW).is_err(), "{:?}", plan.changes);
}

#[test]
fn dropping_a_table_with_a_bare_cross_schema_inbound_fk_is_refused() {
    // public `posts` points at modeled `blog.authors` by the bare target the
    // planner stores. Table names are unique across schemas, so the bare
    // name can only mean that table.
    let mut authors = in_schema(posts_with(vec![]), "blog");
    authors.name = "authors".to_owned();
    let mut fk = col("author_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new("authors", "id"));
    let posts = posts_with(vec![fk]);
    let plan = diff_schema(
        &[authors, posts.clone()],
        &parsed(vec![posts], vec![]),
        ALLOW,
    );
    assert!(guard_plan(&plan, ALLOW).is_err(), "{:?}", plan.changes);
}

#[test]
fn dropping_a_table_is_not_blocked_by_an_fk_to_a_same_named_table_elsewhere() {
    // `posts` references `auth.authors`; the table dropped is `blog.authors`.
    let mut blog_authors = in_schema(posts_with(vec![]), "blog");
    blog_authors.name = "authors".to_owned();
    let mut fk = col("author_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new("auth.authors", "id"));
    let posts = posts_with(vec![fk]);
    let plan = diff_schema(
        &[blog_authors, posts.clone()],
        &parsed(vec![posts], vec![]),
        ALLOW,
    );
    assert!(guard_plan(&plan, ALLOW).is_ok(), "{:?}", plan.changes);
}

#[test]
fn the_same_index_name_in_two_schemas_is_not_a_collision() {
    let mut a = posts_with(vec![col("x", ColumnType::Text)]);
    a.indexes
        .push(Index::new("idx_shared", vec!["x".to_owned()], false));
    let mut b = in_schema(posts_with(vec![col("x", ColumnType::Text)]), "blog");
    b.name = "other".to_owned();
    b.indexes
        .push(Index::new("idx_shared", vec!["x".to_owned()], false));
    let plan = diff_schema(&[], &parsed(vec![a, b], vec![]), DEFAULT_OPTS);
    assert!(
        guard_plan(&plan, DEFAULT_OPTS).is_ok(),
        "{:?}",
        plan.changes
    );
}

#[test]
fn the_same_index_name_twice_in_one_schema_is_still_refused() {
    let mut a = in_schema(posts_with(vec![col("x", ColumnType::Text)]), "blog");
    a.indexes
        .push(Index::new("idx_shared", vec!["x".to_owned()], false));
    let mut b = in_schema(posts_with(vec![col("x", ColumnType::Text)]), "blog");
    b.name = "other".to_owned();
    b.indexes
        .push(Index::new("idx_shared", vec!["x".to_owned()], false));
    let plan = diff_schema(&[], &parsed(vec![a, b], vec![]), DEFAULT_OPTS);
    assert!(guard_plan(&plan, DEFAULT_OPTS).is_err());
}

#[test]
fn moving_a_table_to_another_schema_is_refused() {
    let base = in_schema(posts_with(vec![]), "blog");
    let want = in_schema(posts_with(vec![]), "news");
    let plan = diff_schema(&[base], &parsed(vec![want], vec![]), ALLOW);
    let err = guard_plan(&plan, ALLOW).expect_err("a schema move is not generated");
    assert!(err.to_string().contains("blog"), "{err}");
    assert!(err.to_string().contains("news"), "{err}");
}

#[test]
fn same_table_name_in_two_schemas_is_refused() {
    let a = in_schema(posts_with(vec![]), "blog");
    let b = in_schema(posts_with(vec![]), "news");
    let plan = diff_schema(&[], &parsed(vec![a, b], vec![]), DEFAULT_OPTS);
    let err = guard_plan(&plan, DEFAULT_OPTS).expect_err("ambiguous names");
    assert!(err.to_string().contains("posts"), "{err}");
}

#[test]
fn create_table_bigserial_pk_renders_bigserial() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::CreateTable(posts_with(vec![col(
            "body",
            ColumnType::Text,
        )]))],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("id BIGSERIAL PRIMARY KEY"),
        "bigserial PK: {up}"
    );
    assert!(
        !up.contains("id BIGINT"),
        "must not render BIGINT for the id PK: {up}"
    );
    assert!(up.contains("body TEXT NOT NULL"), "body column: {up}");
}

#[test]
fn create_table_uuid_pk_renders_gen_random_uuid() {
    let mut t = Table::new("posts", Backend::Postgres);
    let mut id = col("id", ColumnType::Uuid);
    id.primary_key = true;
    // The `IdKind::Uuid` shape renders only with this exact default, the string
    // `parse::convention_default` records and introspection preserves.
    id.default = Some(ColumnDefault::Sql("gen_random_uuid()".to_owned()));
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::CreateTable(t)],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("id UUID PRIMARY KEY DEFAULT gen_random_uuid()"),
        "uuid PK: {up}"
    );
}

#[test]
fn create_table_uuid_pk_renders_the_v4_expression_on_sqlite() {
    let mut t = Table::new("posts", Backend::Sqlite);
    let mut id = col("id", ColumnType::Uuid);
    id.primary_key = true;
    id.default = Some(ColumnDefault::Sql(
        autumn_schema_core::SQLITE_UUID_V4_SQL.to_owned(),
    ));
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![SchemaChange::CreateTable(t)],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(4)))"),
        "uuid PK: {up}"
    );
    // The shape owns the default: it is not appended a second time.
    assert_eq!(up.matches("randomblob(4)").count(), 1, "{up}");
}

/// `SQLite` introspection reads the generated UUID key as `TEXT`, not `Uuid`.
/// A table rebuild from that shape must still write the key as the shape does,
/// with the default in parentheses. A bare function call is a syntax error.
#[test]
fn rebuild_from_an_introspected_sqlite_uuid_key_keeps_the_parenthesized_default() {
    let mut t = Table::new("posts", Backend::Sqlite);
    let mut id = col("id", ColumnType::Text);
    id.primary_key = true;
    id.default = Some(ColumnDefault::Sql(
        autumn_schema_core::SQLITE_UUID_V4_SQL.to_owned(),
    ));
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    assert_eq!(single_pk_column(&t).map(|(_, k)| k), Some(IdKind::Uuid));
    let body = render_create_table_body("posts", &t, Backend::Sqlite);
    assert!(
        body.contains("id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(4)))"),
        "{body}"
    );
    // A non-key column with the same default is parenthesized too.
    let mut other = col("ref", ColumnType::Text);
    other.default = Some(ColumnDefault::Sql(
        autumn_schema_core::SQLITE_UUID_V4_SQL.to_owned(),
    ));
    let def = render_column_def(&other, Backend::Sqlite, false);
    assert!(def.contains("DEFAULT (lower(hex(randomblob(4)))"), "{def}");
}

#[test]
fn pk_kind_for_uuid_accepts_the_sqlite_convention_default() {
    let mut conv = col("id", ColumnType::Uuid);
    conv.primary_key = true;
    conv.default = Some(ColumnDefault::Sql(
        autumn_schema_core::SQLITE_UUID_V4_SQL.to_owned(),
    ));
    assert_eq!(pk_kind_for(&conv), Some(IdKind::Uuid));
}

#[test]
fn pk_kind_for_uuid_is_gated_on_the_convention_default() {
    // Convention `gen_random_uuid()` default → the `IdKind::Uuid` shape.
    let mut conv = col("id", ColumnType::Uuid);
    conv.primary_key = true;
    conv.default = Some(ColumnDefault::Sql("gen_random_uuid()".to_owned()));
    assert_eq!(pk_kind_for(&conv), Some(IdKind::Uuid));
    // A leading/trailing whitespace variant still resolves (trim-tolerant).
    let mut conv_ws = col("id", ColumnType::Uuid);
    conv_ws.primary_key = true;
    conv_ws.default = Some(ColumnDefault::Sql("  gen_random_uuid()  ".to_owned()));
    assert_eq!(pk_kind_for(&conv_ws), Some(IdKind::Uuid));

    // A non-convention default (`uuid_generate_v4()`) → None (ordinary column).
    let mut v4 = col("id", ColumnType::Uuid);
    v4.primary_key = true;
    v4.default = Some(ColumnDefault::Sql("uuid_generate_v4()".to_owned()));
    assert_eq!(pk_kind_for(&v4), None);

    // No default → None (ordinary column; the PK is expressed table-level).
    let mut none = col("id", ColumnType::Uuid);
    none.primary_key = true;
    assert_eq!(pk_kind_for(&none), None);
}

#[test]
fn pk_kind_for_honors_plain_serial_marker() {
    // An explicit `Some(Plain)` Int64 PK must NOT reconstruct as BigSerial (that
    // would fabricate auto-increment on a rebuild/rollback).
    let mut plain = col("id", ColumnType::Int64);
    plain.primary_key = true;
    plain.serial = Some(SerialKind::Plain);
    assert_eq!(pk_kind_for(&plain), None, "a Plain PK is a plain column");

    // A `BigSerial`-marked (or legacy `None`) Int64 PK keeps the BigSerial shape.
    let mut big = col("id", ColumnType::Int64);
    big.primary_key = true;
    big.serial = Some(SerialKind::BigSerial);
    assert_eq!(pk_kind_for(&big), Some(IdKind::BigSerial));
    let mut legacy = col("id", ColumnType::Int64);
    legacy.primary_key = true; // serial: None (legacy/unknown)
    assert_eq!(pk_kind_for(&legacy), Some(IdKind::BigSerial));
}

#[test]
fn plain_pk_reconstructs_without_bigserial_or_autoincrement() {
    for (backend, forbidden) in [
        (Backend::Postgres, "BIGSERIAL"),
        (Backend::Sqlite, "AUTOINCREMENT"),
    ] {
        let mut t = Table::new("ledger", backend);
        let mut id = col("id", ColumnType::Int64);
        id.primary_key = true;
        id.serial = Some(SerialKind::Plain);
        t.primary_key.push("id".to_owned());
        t.columns.push(id);
        let body = render_create_table_body("ledger", &t, backend);
        assert!(
            !body.contains(forbidden),
            "a Plain PK must not render {forbidden} on {backend:?}: {body}"
        );
        assert!(
            body.contains("PRIMARY KEY (id)"),
            "a Plain PK renders a table-level primary key on {backend:?}: {body}"
        );
    }
}

// -- SQLite affinity-aware type comparison -------------------------------

#[test]
fn sqlite_type_comparison_is_affinity_aware_but_pg_stays_exact() {
    // On SQLite, types that collapse to the same declared type are equivalent.
    for (a, b) in [
        (ColumnType::Int32, ColumnType::Int64),
        (ColumnType::Int64, ColumnType::Bool),
        (ColumnType::Float32, ColumnType::Float64),
        (ColumnType::Text, ColumnType::Timestamp),
        (ColumnType::Timestamp, ColumnType::TimestampTz),
    ] {
        assert!(
            column_types_equivalent(&a, &b, Backend::Sqlite),
            "{a:?} and {b:?} share a SQLite affinity class"
        );
        // Postgres keeps exact equality — these are genuinely distinct there.
        assert!(
            !column_types_equivalent(&a, &b, Backend::Postgres),
            "{a:?} vs {b:?} must still differ on Postgres"
        );
    }
    // A genuine class change still drifts on SQLite.
    assert!(!column_types_equivalent(
        &ColumnType::Int64,
        &ColumnType::Text,
        Backend::Sqlite
    ));
    assert!(!column_types_equivalent(
        &ColumnType::Bytes,
        &ColumnType::Text,
        Backend::Sqlite
    ));
    // Opaque (verbatim) types require exact equality even on SQLite.
    let a = ColumnType::Opaque {
        pg_type: "citext".to_owned(),
    };
    let b = ColumnType::Opaque {
        pg_type: "hstore".to_owned(),
    };
    assert!(!column_types_equivalent(&a, &b, Backend::Sqlite));
    assert!(column_types_equivalent(&a, &a.clone(), Backend::Sqlite));
}

#[test]
fn attachment_and_json_are_equivalent_on_both_backends_despite_introspection_ambiguity() {
    // Postgres introspection reads a `JSONB` column as `Attachment` even when the model field
    // is `Json` (#1341). Without this exception every such diff reports a spurious type change.
    assert!(column_types_equivalent(
        &ColumnType::Attachment,
        &ColumnType::Json,
        Backend::Postgres
    ));
    assert!(column_types_equivalent(
        &ColumnType::Json,
        &ColumnType::Attachment,
        Backend::Postgres
    ));
    // Asserted on SQLite too, so it does not depend on the affinity mapping.
    assert!(column_types_equivalent(
        &ColumnType::Attachment,
        &ColumnType::Json,
        Backend::Sqlite
    ));
    // A genuinely different type is still NOT equivalent to either.
    assert!(!column_types_equivalent(
        &ColumnType::Attachment,
        &ColumnType::Text,
        Backend::Postgres
    ));
    assert!(!column_types_equivalent(
        &ColumnType::Json,
        &ColumnType::Text,
        Backend::Postgres
    ));
}

#[test]
fn pg_diff_reports_no_alter_between_attachment_and_json() {
    // End-to-end: a `json` model field diffed against a pulled `Attachment`
    // column (both physically `JSONB`) must not emit `AlterColumnType`.
    let mut base = Table::new("posts", Backend::Postgres);
    base.managed = true;
    base.columns.push(col("meta", ColumnType::Attachment));
    let mut want = Table::new("posts", Backend::Postgres);
    want.managed = true;
    want.columns.push(col("meta", ColumnType::Json));
    let plan = diff_schema(
        std::slice::from_ref(&base),
        &parsed(vec![want], vec![]),
        AUTHORITATIVE,
    );
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::AlterColumnType { .. })),
        "Attachment vs Json on the same JSONB column must not drift: {:?}",
        plan.changes
    );

    // A genuine type change (Json -> Text) still drifts.
    let mut want2 = Table::new("posts", Backend::Postgres);
    want2.managed = true;
    want2.columns.push(col("meta", ColumnType::Text));
    let plan2 = diff_schema(&[base], &parsed(vec![want2], vec![]), AUTHORITATIVE);
    assert!(
        plan2
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::AlterColumnType { .. })),
        "a genuine type change must still drift on Postgres: {:?}",
        plan2.changes
    );
}

#[test]
fn sqlite_diff_no_alter_within_affinity_class_but_drifts_across() {
    // Baseline `views: Int64` (pulled), model `views: Int32` — same INTEGER class
    // on SQLite → NO AlterColumnType.
    let mut base = Table::new("posts", Backend::Sqlite);
    base.managed = true;
    base.columns.push(col("views", ColumnType::Int64));
    let mut want = Table::new("posts", Backend::Sqlite);
    want.managed = true;
    want.columns.push(col("views", ColumnType::Int32));
    let plan = diff_schema(
        std::slice::from_ref(&base),
        &parsed(vec![want], vec![]),
        AUTHORITATIVE,
    );
    assert!(
        !plan
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::AlterColumnType { .. })),
        "same-class INTEGER change must not drift on SQLite: {:?}",
        plan.changes
    );

    // A cross-class change (Int64 → Text) still drifts.
    let mut want2 = Table::new("posts", Backend::Sqlite);
    want2.managed = true;
    want2.columns.push(col("views", ColumnType::Text));
    let plan2 = diff_schema(&[base], &parsed(vec![want2], vec![]), AUTHORITATIVE);
    assert!(
        plan2
            .changes
            .iter()
            .any(|c| matches!(c, SchemaChange::AlterColumnType { .. })),
        "a cross-class change must still drift on SQLite: {:?}",
        plan2.changes
    );
}

/// A convention UUID PK (`DEFAULT gen_random_uuid()`) renders the `IdKind::Uuid`
/// shape verbatim — the `gen_random_uuid()` default is not double-emitted.
#[test]
fn create_table_convention_uuid_pk_renders_id_kind_shape() {
    let mut t = Table::new("sessions", Backend::Postgres);
    let mut id = col("id", ColumnType::Uuid);
    id.primary_key = true;
    id.default = Some(ColumnDefault::Sql("gen_random_uuid()".to_owned()));
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    let body = render_create_table_body("sessions", &t, Backend::Postgres);
    assert!(
        body.contains("id UUID PRIMARY KEY DEFAULT gen_random_uuid()"),
        "convention UUID PK renders the IdKind::Uuid shape: {body}"
    );
    assert_eq!(
        body.matches("gen_random_uuid()").count(),
        1,
        "the convention default is emitted exactly once: {body}"
    );
}

/// A UUID PK with NO default must NOT gain a `gen_random_uuid()` default on
/// recreation: it renders as an ordinary `UUID` column plus a table-level
/// `PRIMARY KEY (id)` clause, preserving "no default".
#[test]
fn create_table_uuid_pk_without_default_renders_ordinary_column_with_pk() {
    let mut t = Table::new("tokens", Backend::Postgres);
    let mut id = col("id", ColumnType::Uuid);
    id.primary_key = true;
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    t.columns.push(col("label", ColumnType::Text));
    let body = render_create_table_body("tokens", &t, Backend::Postgres);
    assert!(
        body.contains("id UUID NOT NULL"),
        "no-default UUID PK renders as an ordinary UUID column: {body}"
    );
    assert!(
        !body.contains("gen_random_uuid()"),
        "no default must be invented on recreation: {body}"
    );
    assert!(
        body.contains("PRIMARY KEY (id)"),
        "the PK is still expressed via the table-level clause: {body}"
    );
}

/// A brownfield UUID PK whose default is a NON-convention expression
/// (`uuid_generate_v4()`) renders that default verbatim — recreation preserves the
/// real UUID-generation behavior rather than silently swapping it for
/// `gen_random_uuid()`.
#[test]
fn create_table_uuid_pk_with_non_convention_default_renders_it_verbatim() {
    let mut t = Table::new("tokens", Backend::Postgres);
    let mut id = col("id", ColumnType::Uuid);
    id.primary_key = true;
    id.default = Some(ColumnDefault::Sql("uuid_generate_v4()".to_owned()));
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    let body = render_create_table_body("tokens", &t, Backend::Postgres);
    assert!(
        body.contains("id UUID NOT NULL DEFAULT uuid_generate_v4()"),
        "the real non-convention default renders verbatim: {body}"
    );
    assert!(
        !body.contains("gen_random_uuid()"),
        "the convention default is never substituted: {body}"
    );
    assert!(
        body.contains("PRIMARY KEY (id)"),
        "the PK is still expressed via the table-level clause: {body}"
    );
}

/// A brownfield single-column `Int32` PK whose default is a `nextval(...)`
/// sequence (a `SERIAL PRIMARY KEY`) recreates as `SERIAL PRIMARY KEY` — the
/// explicit default is suppressed and auto-increment is preserved, mirroring the
/// `Int64` → `BIGSERIAL` path. It must NOT render `INTEGER … DEFAULT nextval`.
#[test]
fn create_table_int4_serial_pk_renders_serial() {
    let mut t = Table::new("counters", Backend::Postgres);
    let mut id = col("id", ColumnType::Int32);
    id.primary_key = true;
    id.default = Some(ColumnDefault::Sql(
        "nextval('counters_id_seq'::regclass)".to_owned(),
    ));
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    t.columns.push(col("label", ColumnType::Text));
    let body = render_create_table_body("counters", &t, Backend::Postgres);
    assert!(
        body.contains("id SERIAL PRIMARY KEY"),
        "int4 SERIAL PK renders SERIAL: {body}"
    );
    assert!(
        !body.contains("nextval") && !body.contains("id INTEGER"),
        "the explicit nextval default is suppressed (no INTEGER … DEFAULT nextval): {body}"
    );
}

/// A single-column `Int32` PK with NO default is a plain integer PK (no
/// auto-increment): it renders `INTEGER` with a table-level `PRIMARY KEY` clause,
/// never `SERIAL`.
#[test]
fn create_table_int4_pk_without_default_renders_plain_integer() {
    let mut t = Table::new("counters", Backend::Postgres);
    let mut id = col("id", ColumnType::Int32);
    id.primary_key = true;
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    let body = render_create_table_body("counters", &t, Backend::Postgres);
    assert!(
        !body.contains("SERIAL"),
        "a plain int4 PK must not become SERIAL: {body}"
    );
    assert!(
        body.contains("id INTEGER NOT NULL") && body.contains("PRIMARY KEY (id)"),
        "a plain int4 PK renders a plain INTEGER column with a table-level PRIMARY KEY: {body}"
    );
}

/// The existing `Int64` PK path is unchanged: `BIGSERIAL PRIMARY KEY`.
#[test]
fn create_table_int8_pk_still_renders_bigserial() {
    let t = posts_with(vec![col("body", ColumnType::Text)]);
    let body = render_create_table_body("posts", &t, Backend::Postgres);
    assert!(
        body.contains("id BIGSERIAL PRIMARY KEY"),
        "int8 PK renders BIGSERIAL: {body}"
    );
}

#[test]
fn create_table_composite_pk_uses_table_clause() {
    let mut t = Table::new("memberships", Backend::Postgres);
    let mut a = col("user_id", ColumnType::Int64);
    a.primary_key = true;
    let mut b = col("group_id", ColumnType::Int64);
    b.primary_key = true;
    t.columns.push(a);
    t.columns.push(b);
    t.primary_key.push("user_id".to_owned());
    t.primary_key.push("group_id".to_owned());
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::CreateTable(t)],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("user_id BIGINT NOT NULL"),
        "columns rendered normally: {up}"
    );
    assert!(
        up.contains("PRIMARY KEY (user_id, group_id)"),
        "table-level PK: {up}"
    );
}

#[test]
fn add_column_not_null_no_default_has_safety_comment() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddColumn {
            table: "posts".to_owned(),
            column: col("title", ColumnType::Text),
        }],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("-- autumn-safety: potentially-blocking"),
        "safety comment: {up}"
    );
    assert!(
        up.contains("ALTER TABLE posts ADD COLUMN title TEXT NOT NULL;"),
        "{up}"
    );
}

#[test]
fn add_column_nullable_no_safety_comment() {
    let mut bio = col("bio", ColumnType::Text);
    bio.nullable = true;
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddColumn {
            table: "posts".to_owned(),
            column: bio,
        }],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        !up.contains("autumn-safety"),
        "no safety comment for nullable: {up}"
    );
    assert!(
        up.contains("ALTER TABLE posts ADD COLUMN bio TEXT NULL;"),
        "{up}"
    );
}

#[test]
fn add_not_null_column_without_default_is_refused() {
    // Adding a NOT NULL, no-default column to an *existing* table is unappliable
    // on a table that already has rows — refused, with no override.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddColumn {
            table: "posts".to_owned(),
            column: col("title", ColumnType::Text),
        }],
    };
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    match &err {
        DiffError::RequiredColumnWithoutDefault { table, column } => {
            assert_eq!(table, "posts");
            assert_eq!(column, "title");
        }
        other => panic!("expected RequiredColumnWithoutDefault, got {other:?}"),
    }
    assert!(
        err.to_string()
            .contains("cannot add required column `posts.title`"),
        "message: {err}"
    );
    // No override: the SQL is unappliable, not merely destructive.
    assert!(
        matches!(
            guard_plan(&plan, ALLOW).unwrap_err(),
            DiffError::RequiredColumnWithoutDefault { .. }
        ),
        "must refuse even with --allow-destructive"
    );
}

#[test]
fn add_not_null_column_with_default_is_allowed() {
    // Existing rows get the default, so the add is appliable.
    let mut created = col("created_at", ColumnType::Timestamp);
    created.default = Some(ColumnDefault::Now);
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddColumn {
            table: "posts".to_owned(),
            column: created,
        }],
    };
    guard_plan(&plan, DEFAULT_OPTS).expect("NOT NULL with a default is appliable");
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE posts ADD COLUMN created_at TIMESTAMP NOT NULL DEFAULT NOW();"),
        "{up}"
    );
}

#[test]
fn add_nullable_column_is_allowed() {
    let mut bio = col("bio", ColumnType::Text);
    bio.nullable = true;
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddColumn {
            table: "posts".to_owned(),
            column: bio,
        }],
    };
    guard_plan(&plan, DEFAULT_OPTS).expect("nullable add is appliable");
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE posts ADD COLUMN bio TEXT NULL;"),
        "{up}"
    );
}

#[test]
fn create_table_with_not_null_no_default_column_is_not_refused() {
    // The new table is empty, so the required-column guard must not fire.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::CreateTable(posts_with(vec![col(
            "title",
            ColumnType::Text,
        )]))],
    };
    guard_plan(&plan, DEFAULT_OPTS).expect("CreateTable with a NOT NULL column is empty-safe");
    let up = emit_up_sql(&plan).expect("emit");
    assert!(up.contains("title TEXT NOT NULL"), "{up}");
}

#[test]
fn set_not_null_on_existing_column_is_refused() {
    // Existing NULLs make SET NOT NULL unappliable, so it is refused with no override.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::SetNotNull {
            table: "posts".to_owned(),
            column: "bio".to_owned(),
        }],
    };
    let err = guard_plan(&plan, DEFAULT_OPTS).unwrap_err();
    match &err {
        DiffError::SetNotNullRequiresBackfill { table, column } => {
            assert_eq!(table, "posts");
            assert_eq!(column, "bio");
        }
        other => panic!("expected SetNotNullRequiresBackfill, got {other:?}"),
    }
    assert!(
        err.to_string().contains("cannot set `posts.bio` NOT NULL"),
        "message: {err}"
    );
    // No override: the SQL is unappliable, not merely destructive.
    assert!(
        matches!(
            guard_plan(&plan, ALLOW).unwrap_err(),
            DiffError::SetNotNullRequiresBackfill { .. }
        ),
        "must refuse even with --allow-destructive"
    );
}

#[test]
fn drop_not_null_is_allowed() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::DropNotNull {
            table: "posts".to_owned(),
            column: "bio".to_owned(),
        }],
    };
    guard_plan(&plan, DEFAULT_OPTS).expect("DROP NOT NULL is always appliable");
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE posts ALTER COLUMN bio DROP NOT NULL;"),
        "{up}"
    );
}

#[test]
fn add_column_renders_only_the_column_not_the_index() {
    // The reference auto-index arrives as a separate `AddIndex`, so rendering it inline in
    // `AddColumn` would create it twice and fail the migration.
    let mut author = col("author_id", ColumnType::Int64);
    author.nullable = true;
    author.references = Some(ForeignKey::new("users", "id"));
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddColumn {
            table: "posts".to_owned(),
            column: author,
        }],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(up.contains("REFERENCES users(id)"), "fk clause: {up}");
    assert!(
        !up.contains("CREATE INDEX"),
        "the reference index is a separate AddIndex change, not inline: {up}"
    );
}

#[test]
fn add_reference_column_emits_index_exactly_once() {
    // The parser puts `idx_<t>_<c>` in `table.indexes` and the column carries `references`,
    // so a new reference column yields both `AddColumn` and `AddIndex`.
    let base = vec![posts_with(vec![])];
    let mut author = col("author_id", ColumnType::Int64);
    author.nullable = true;
    author.references = Some(ForeignKey::new("users", "id"));
    let mut want_table = posts_with(vec![author]);
    want_table.indexes.push(Index {
        name: "idx_posts_author_id".to_owned(),
        columns: vec!["author_id".to_owned()],
        unique: false,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let plan = diff_schema(&base, &parsed(vec![want_table], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    assert_eq!(
        up.matches("CREATE INDEX idx_posts_author_id").count(),
        1,
        "the reference index must be emitted exactly once: {up}"
    );
    assert!(
        up.contains("ALTER TABLE posts ADD COLUMN author_id BIGINT NULL REFERENCES users(id);"),
        "the column is still added: {up}"
    );
}

#[test]
fn alter_type_and_set_not_null_templates() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::AlterColumnType {
                table: "posts".to_owned(),
                column: "views".to_owned(),
                from: ColumnType::Int32,
                to: ColumnType::Int64,
            },
            SchemaChange::SetNotNull {
                table: "posts".to_owned(),
                column: "views".to_owned(),
            },
        ],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE posts ALTER COLUMN views TYPE BIGINT;"),
        "{up}"
    );
    assert!(
        up.contains("ALTER TABLE posts ALTER COLUMN views SET NOT NULL;"),
        "{up}"
    );
}

#[test]
fn create_unique_index_and_drop_index_templates() {
    let up = index_sql(
        "posts",
        &Index {
            name: "idx_posts_slug_unique".to_owned(),
            columns: vec!["slug".to_owned()],
            unique: true,
            definition: None,
            is_partial: false,
            key_columns: Vec::new(),
        },
    );
    assert_eq!(
        up,
        "CREATE UNIQUE INDEX idx_posts_slug_unique ON posts (slug);"
    );

    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::DropIndex {
            table: "posts".to_owned(),
            index: Index {
                name: "idx_posts_slug".to_owned(),
                columns: vec!["slug".to_owned()],
                unique: false,
                definition: None,
                is_partial: false,
                key_columns: Vec::new(),
            },
        }],
    };
    // DropIndex is not destructive, so it emits without a guard.
    let sql = emit_up_sql(&plan).expect("emit");
    assert_eq!(sql, "DROP INDEX idx_posts_slug;\n");
}

#[test]
fn up_ordering_is_canonical() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::DropTable(Table::new("legacy", Backend::Postgres)),
            SchemaChange::DropColumn {
                table: "posts".to_owned(),
                column: col("old", ColumnType::Text),
            },
            SchemaChange::AddIndex {
                table: "posts".to_owned(),
                index: Index {
                    name: "idx_posts_new".to_owned(),
                    columns: vec!["new".to_owned()],
                    unique: false,
                    definition: None,
                    is_partial: false,
                    key_columns: Vec::new(),
                },
            },
            SchemaChange::AddColumn {
                table: "posts".to_owned(),
                column: {
                    let mut c = col("new", ColumnType::Text);
                    c.nullable = true;
                    c
                },
            },
            SchemaChange::CreateTable(posts_with(vec![])),
        ],
    };
    let up = emit_up_sql(&plan).expect("emit");
    let create = up.find("CREATE TABLE posts").expect("create present");
    let add = up.find("ADD COLUMN new").expect("add present");
    let index = up.find("idx_posts_new").expect("index present");
    let drop_col = up.find("DROP COLUMN old").expect("drop col present");
    let drop_table = up.find("DROP TABLE legacy").expect("drop table present");
    assert!(create < add, "create before add");
    assert!(add < index, "add before index");
    assert!(index < drop_col, "index before drop col");
    assert!(drop_col < drop_table, "drop col before drop table");
}

#[test]
fn replaced_index_drops_before_add_in_up_and_inverts_in_down() {
    // A same-named index whose shape changed becomes DropIndex(old) + AddIndex(new). Up must
    // drop before create or PG rejects the name; down drops the new before recreating the old.
    let old = Index {
        name: "idx_posts_slug".to_owned(),
        columns: vec!["slug".to_owned()],
        unique: false,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    let new = Index {
        name: "idx_posts_slug".to_owned(),
        columns: vec!["slug".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    let mut base_table = posts_with(vec![col("slug", ColumnType::Text)]);
    base_table.indexes.push(old);
    let mut want_table = posts_with(vec![col("slug", ColumnType::Text)]);
    want_table.indexes.push(new);

    let plan = diff_schema(
        &[base_table],
        &parsed(vec![want_table], vec![]),
        DEFAULT_OPTS,
    );
    assert_eq!(plan.changes.len(), 2, "drop+add of the same name: {plan:?}");

    let up = emit_up_sql(&plan).expect("emit");
    let drop = up
        .find("DROP INDEX idx_posts_slug;")
        .expect("up drop present");
    let create = up
        .find("CREATE UNIQUE INDEX idx_posts_slug")
        .expect("up create present");
    assert!(
        drop < create,
        "DROP must precede CREATE for a replaced index: {up}"
    );

    let down = emit_down_sql(&plan).expect("emit");
    let d_drop = down
        .find("DROP INDEX idx_posts_slug;")
        .expect("down drop present");
    let d_create = down
        .find("CREATE INDEX idx_posts_slug ON posts (slug);")
        .expect("down recreate (old, non-unique) present");
    assert!(
        d_drop < d_create,
        "down: drop the new before recreating the old: {down}"
    );
}

#[test]
fn unrelated_drop_index_still_after_add_index() {
    // A DropIndex whose name is NOT re-added keeps the general (late) drop
    // bucket, so an unrelated add still renders before it.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::DropIndex {
                table: "posts".to_owned(),
                index: Index {
                    name: "idx_posts_old".to_owned(),
                    columns: vec!["old".to_owned()],
                    unique: false,
                    definition: None,
                    is_partial: false,
                    key_columns: Vec::new(),
                },
            },
            SchemaChange::AddIndex {
                table: "posts".to_owned(),
                index: Index {
                    name: "idx_posts_new".to_owned(),
                    columns: vec!["new".to_owned()],
                    unique: false,
                    definition: None,
                    is_partial: false,
                    key_columns: Vec::new(),
                },
            },
        ],
    };
    let up = emit_up_sql(&plan).expect("emit");
    let add = up.find("CREATE INDEX idx_posts_new").expect("add present");
    let drop = up.find("DROP INDEX idx_posts_old;").expect("drop present");
    assert!(
        add < drop,
        "an unrelated add still precedes an unrelated drop: {up}"
    );
}

#[test]
fn create_tables_topologically_ordered_by_fk() {
    // `comments` references `posts` but sorts first, so a lexical order would create it
    // before its target. The referenced table is created first and dropped last.
    let posts = posts_with(vec![col("body", ColumnType::Text)]);
    let mut post_ref = col("post_id", ColumnType::Int64);
    post_ref.references = Some(ForeignKey::new("posts", "id"));
    let comments = posts_ref_table("comments", post_ref);

    let plan = diff_schema(&[], &parsed(vec![comments, posts], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    let p = up.find("CREATE TABLE posts").expect("posts present");
    let c = up.find("CREATE TABLE comments").expect("comments present");
    assert!(
        p < c,
        "referenced `posts` must be created before referencing `comments`: {up}"
    );

    let down = emit_down_sql(&plan).expect("emit");
    let dp = down.find("DROP TABLE posts").expect("down posts");
    let dc = down.find("DROP TABLE comments").expect("down comments");
    assert!(
        dc < dp,
        "down: drop referencing `comments` before referenced `posts`: {down}"
    );
}

#[test]
fn create_table_fk_cycle_is_refused() {
    // Inline REFERENCES cannot express a cycle between new tables, so it is refused rather
    // than emitted as invalid SQL.
    let mut a_b = col("b_id", ColumnType::Int64);
    a_b.references = Some(ForeignKey::new("b", "id"));
    let table_a = posts_ref_table("a", a_b);
    let mut b_a = col("a_id", ColumnType::Int64);
    b_a.references = Some(ForeignKey::new("a", "id"));
    let table_b = posts_ref_table("b", b_a);

    let plan = diff_schema(&[], &parsed(vec![table_a, table_b], vec![]), DEFAULT_OPTS);
    let err = emit_up_sql(&plan).unwrap_err();
    let EmitError::CyclicTableDependencies { tables } = &err else {
        panic!("expected CyclicTableDependencies, got {err:?}");
    };
    assert_eq!(
        *tables,
        vec!["a".to_owned(), "b".to_owned()],
        "names the cycle"
    );
}

#[test]
fn down_add_column_inverts_to_drop_clean() {
    let mut bio = col("bio", ColumnType::Text);
    bio.nullable = true;
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddColumn {
            table: "posts".to_owned(),
            column: bio,
        }],
    };
    let down = emit_down_sql(&plan).expect("emit");
    assert_eq!(down, "ALTER TABLE posts DROP COLUMN bio;\n");
    assert!(!down.contains("irreversible"), "clean, no marker: {down}");
}

#[test]
fn down_drop_column_reads_add_with_irreversible_marker() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::DropColumn {
            table: "posts".to_owned(),
            column: {
                let mut c = col("nickname", ColumnType::Text);
                c.nullable = true;
                c
            },
        }],
    };
    let down = emit_down_sql(&plan).expect("emit");
    assert!(
        down.contains("-- irreversible: column data dropped"),
        "irreversible marker: {down}"
    );
    assert!(
        down.contains("ALTER TABLE posts ADD COLUMN nickname TEXT NULL;"),
        "re-adds from baseline: {down}"
    );
}

#[test]
fn down_drop_table_recreates_with_marker() {
    let mut t = posts_with(vec![col("body", ColumnType::Text)]);
    t.indexes.push(Index {
        name: "idx_posts_body".to_owned(),
        columns: vec!["body".to_owned()],
        unique: false,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    });
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::DropTable(t)],
    };
    let down = emit_down_sql(&plan).expect("emit");
    assert!(
        down.contains("-- irreversible: table data dropped"),
        "marker: {down}"
    );
    assert!(
        down.contains("CREATE TABLE posts"),
        "recreates the table: {down}"
    );
    assert!(
        down.contains("id BIGSERIAL PRIMARY KEY"),
        "recreates PK: {down}"
    );
    assert!(
        down.contains("CREATE INDEX idx_posts_body ON posts (body);"),
        "recreates its indexes: {down}"
    );
}

#[test]
fn down_alter_type_marked_irreversible() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AlterColumnType {
            table: "posts".to_owned(),
            column: "views".to_owned(),
            from: ColumnType::Int32,
            to: ColumnType::Int64,
        }],
    };
    let down = emit_down_sql(&plan).expect("emit");
    assert!(
        down.contains("-- irreversible: a narrowing type change"),
        "marker: {down}"
    );
    assert!(
        down.contains("ALTER TABLE posts ALTER COLUMN views TYPE INTEGER;"),
        "structural inverse restores the `from` type: {down}"
    );
}

#[test]
fn down_set_default_from_none_drops_default() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::SetDefault {
            table: "posts".to_owned(),
            column: "created_at".to_owned(),
            to: ColumnDefault::Now,
            from: None,
        }],
    };
    let down = emit_down_sql(&plan).expect("emit");
    assert_eq!(
        down,
        "ALTER TABLE posts ALTER COLUMN created_at DROP DEFAULT;\n"
    );
}

#[test]
fn down_set_default_from_some_restores_it() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::SetDefault {
            table: "posts".to_owned(),
            column: "status".to_owned(),
            to: ColumnDefault::Sql("'live'".to_owned()),
            from: Some(ColumnDefault::Sql("'draft'".to_owned())),
        }],
    };
    let down = emit_down_sql(&plan).expect("emit");
    assert_eq!(
        down,
        "ALTER TABLE posts ALTER COLUMN status SET DEFAULT 'draft';\n"
    );
}

#[test]
fn clean_plan_down_has_no_markers() {
    let mut bio = col("bio", ColumnType::Text);
    bio.nullable = true;
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::CreateTable(posts_with(vec![])),
            SchemaChange::AddColumn {
                table: "posts".to_owned(),
                column: bio,
            },
            SchemaChange::AddIndex {
                table: "posts".to_owned(),
                index: Index {
                    name: "idx_posts_bio".to_owned(),
                    columns: vec!["bio".to_owned()],
                    unique: false,
                    definition: None,
                    is_partial: false,
                    key_columns: Vec::new(),
                },
            },
        ],
    };
    let down = emit_down_sql(&plan).expect("emit");
    assert!(!down.contains("irreversible"), "no markers: {down}");
    assert!(!down.contains("manual"), "no markers: {down}");
}

#[test]
fn down_add_check_named_drops_constraint_unnamed_is_manual() {
    let named = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddCheck {
            table: "posts".to_owned(),
            check: CheckConstraint {
                name: Some("posts_body_len".to_owned()),
                expression: "length(body) > 0".to_owned(),
            },
        }],
    };
    assert_eq!(
        emit_down_sql(&named).expect("emit"),
        "ALTER TABLE posts DROP CONSTRAINT posts_body_len;\n"
    );

    let unnamed = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddCheck {
            table: "posts".to_owned(),
            check: CheckConstraint {
                name: None,
                expression: "length(body) > 0".to_owned(),
            },
        }],
    };
    assert!(
        emit_down_sql(&unnamed)
            .expect("emit")
            .contains("-- manual: unnamed CHECK cannot be auto-dropped"),
        "unnamed check → manual note"
    );
}

#[test]
fn add_foreign_key_up_and_down() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddForeignKey {
            table: "posts".to_owned(),
            column: "author_id".to_owned(),
            foreign_key: ForeignKey::new("users", "id"),
        }],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert_eq!(
        up,
        "ALTER TABLE posts ADD CONSTRAINT posts_author_id_fkey \
             FOREIGN KEY (author_id) REFERENCES users(id);\n"
    );
    let down = emit_down_sql(&plan).expect("emit");
    assert_eq!(
        down,
        "ALTER TABLE posts DROP CONSTRAINT posts_author_id_fkey;\n"
    );
}

/// A `SQLite`-tagged table: a `BigSerial` `id` PK plus the given extra columns
/// and indexes.
fn sqlite_table(name: &str, extra: Vec<Column>, indexes: Vec<Index>) -> Table {
    let mut t = Table::new(name, Backend::Sqlite);
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    t.columns.extend(extra);
    t.indexes = indexes;
    t
}

/// The shared fixture for the `SQLite` rebuild golden/coalescing/real-DB tests:
/// `posts` alters `views` `Int32` → `Int64` and adds an index on `body`.
fn sqlite_rebuild_fixture() -> (MigrationPlan, SchemaContext) {
    let idx = Index {
        name: "idx_posts_body".to_owned(),
        columns: vec!["body".to_owned()],
        unique: false,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    let baseline = sqlite_table(
        "posts",
        vec![
            col("views", ColumnType::Int32),
            col("body", ColumnType::Text),
        ],
        vec![],
    );
    let desired = sqlite_table(
        "posts",
        vec![
            col("views", ColumnType::Int64),
            col("body", ColumnType::Text),
        ],
        vec![idx.clone()],
    );
    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![
            SchemaChange::AlterColumnType {
                table: "posts".to_owned(),
                column: "views".to_owned(),
                from: ColumnType::Int32,
                to: ColumnType::Int64,
            },
            SchemaChange::AddIndex {
                table: "posts".to_owned(),
                index: idx,
            },
        ],
    };
    let ctx = SchemaContext::from_tables(
        std::slice::from_ref(&desired),
        std::slice::from_ref(&baseline),
    );
    (plan, ctx)
}

#[test]
fn sqlite_alter_type_renders_table_rebuild_up_golden() {
    let (plan, ctx) = sqlite_rebuild_fixture();
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");
    let expected = "\
-- autumn: SQLite table rebuild for `posts` — ALTER-family changes require a full table recreate.
-- Transaction semantics: this migration must run inside a single transaction (diesel wraps each
-- migration in one). NOTE: `PRAGMA foreign_keys` is a no-op inside a transaction, so the harness
-- must ensure foreign-key enforcement is disabled around the migration.
-- autumn-safety: this recreate copies columns and re-creates indexes only. DROP TABLE drops the table's TRIGGERS (not restored here); VIEWS that reference the table are not dropped and may be left dangling or block the rename — re-create triggers and repair dependent views in a manual migration.
-- autumn-safety: `PRAGMA foreign_key_check` below only REPORTS violation rows (it does not raise); the recreate copies existing values verbatim and introduces no new orphans, but the migration runner must inspect the pragma's output to treat any pre-existing orphan as an error.
PRAGMA foreign_keys=OFF;
-- preserve the AUTOINCREMENT high-water mark so IDs issued-then-deleted are never reused
CREATE TEMP TABLE _autumn_seq_posts AS SELECT seq FROM sqlite_sequence WHERE name = 'posts';
CREATE TABLE posts__autumn_new (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    views INTEGER NOT NULL,
    body TEXT NOT NULL
);
INSERT INTO posts__autumn_new (id, views, body)
    SELECT id, views, body FROM posts;
DROP TABLE posts;
PRAGMA legacy_alter_table=ON;
ALTER TABLE posts__autumn_new RENAME TO posts;
PRAGMA legacy_alter_table=OFF;
CREATE INDEX idx_posts_body ON posts (body);
UPDATE sqlite_sequence SET seq = (SELECT seq FROM _autumn_seq_posts)
    WHERE name = 'posts' AND (SELECT seq FROM _autumn_seq_posts) IS NOT NULL;
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'posts', (SELECT seq FROM _autumn_seq_posts)
    WHERE (SELECT seq FROM _autumn_seq_posts) IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'posts');
DROP TABLE _autumn_seq_posts;
PRAGMA foreign_key_check;
PRAGMA foreign_keys=ON;
";
    assert_eq!(up, expected, "SQLite up rebuild golden:\n{up}");
}

#[test]
fn sqlite_alter_type_renders_table_rebuild_down_golden() {
    let (plan, ctx) = sqlite_rebuild_fixture();
    let down = emit_down_sql_with_context(&plan, &ctx).expect("emit down");
    let expected = "\
-- irreversible: a SQLite table rebuild rolled back to the prior shape may not restore data lost by a narrowing type change or dropped column
-- autumn: SQLite table rebuild for `posts` — ALTER-family changes require a full table recreate.
-- Transaction semantics: this migration must run inside a single transaction (diesel wraps each
-- migration in one). NOTE: `PRAGMA foreign_keys` is a no-op inside a transaction, so the harness
-- must ensure foreign-key enforcement is disabled around the migration.
-- autumn-safety: this recreate copies columns and re-creates indexes only. DROP TABLE drops the table's TRIGGERS (not restored here); VIEWS that reference the table are not dropped and may be left dangling or block the rename — re-create triggers and repair dependent views in a manual migration.
-- autumn-safety: `PRAGMA foreign_key_check` below only REPORTS violation rows (it does not raise); the recreate copies existing values verbatim and introduces no new orphans, but the migration runner must inspect the pragma's output to treat any pre-existing orphan as an error.
PRAGMA foreign_keys=OFF;
-- preserve the AUTOINCREMENT high-water mark so IDs issued-then-deleted are never reused
CREATE TEMP TABLE _autumn_seq_posts AS SELECT seq FROM sqlite_sequence WHERE name = 'posts';
CREATE TABLE posts__autumn_new (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    views INTEGER NOT NULL,
    body TEXT NOT NULL
);
INSERT INTO posts__autumn_new (id, views, body)
    SELECT id, views, body FROM posts;
DROP TABLE posts;
PRAGMA legacy_alter_table=ON;
ALTER TABLE posts__autumn_new RENAME TO posts;
PRAGMA legacy_alter_table=OFF;
UPDATE sqlite_sequence SET seq = (SELECT seq FROM _autumn_seq_posts)
    WHERE name = 'posts' AND (SELECT seq FROM _autumn_seq_posts) IS NOT NULL;
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'posts', (SELECT seq FROM _autumn_seq_posts)
    WHERE (SELECT seq FROM _autumn_seq_posts) IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'posts');
DROP TABLE _autumn_seq_posts;
PRAGMA foreign_key_check;
PRAGMA foreign_keys=ON;
";
    assert_eq!(down, expected, "SQLite down rebuild golden:\n{down}");
}

#[test]
fn sqlite_down_rebuild_preserves_parser_invisible_column() {
    // At rollback the DB holds `baseline + deltas`, which still has the parser-invisible
    // `status`. The down leg must copy from that shape, not `ctx.desired`, or `status` is lost.
    let mut status_baseline = col("status", ColumnType::Text);
    status_baseline.default = Some(ColumnDefault::Sql("'draft'".to_owned()));
    let baseline = sqlite_table(
        "posts",
        vec![
            col("views", ColumnType::Int32),
            col("body", ColumnType::Text),
            status_baseline,
        ],
        vec![],
    );
    // The parser cannot see `status`.
    let desired = sqlite_table(
        "posts",
        vec![
            col("views", ColumnType::Int64),
            col("body", ColumnType::Text),
        ],
        vec![],
    );
    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![SchemaChange::AlterColumnType {
            table: "posts".to_owned(),
            column: "views".to_owned(),
            from: ColumnType::Int32,
            to: ColumnType::Int64,
        }],
    };
    let ctx = SchemaContext::from_tables(
        std::slice::from_ref(&desired),
        std::slice::from_ref(&baseline),
    );

    let down = emit_down_sql_with_context(&plan, &ctx).expect("emit down");
    assert!(
        down.contains(
            "INSERT INTO posts__autumn_new (id, views, body, status)\n    \
                 SELECT id, views, body, status FROM posts;"
        ),
        "the down rollback copies back the parser-invisible retained column: {down}"
    );

    // The up leg copies baseline into `baseline + deltas`, so `status` round-trips.
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");
    assert!(
        up.contains(
            "INSERT INTO posts__autumn_new (id, views, body, status)\n    \
                 SELECT id, views, body, status FROM posts;"
        ),
        "the up rebuild also carries the parser-invisible retained column: {up}"
    );
}

#[test]
fn postgres_alter_type_still_emits_plain_alter_column() {
    // The same logical change on Postgres emits the direct ALTER, never a rebuild.
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AlterColumnType {
            table: "posts".to_owned(),
            column: "views".to_owned(),
            from: ColumnType::Int32,
            to: ColumnType::Int64,
        }],
    };
    let up = emit_up_sql(&plan).expect("emit up");
    assert_eq!(
        up, "ALTER TABLE posts ALTER COLUMN views TYPE BIGINT;\n",
        "{up}"
    );
    assert!(!up.contains("__autumn_new"), "no rebuild on Postgres: {up}");
}

#[test]
fn sqlite_rebuild_coalesces_alter_and_index_into_one_block() {
    let (plan, ctx) = sqlite_rebuild_fixture();
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");
    assert_eq!(
        up.matches("CREATE TABLE posts__autumn_new").count(),
        1,
        "exactly one rebuild block: {up}"
    );
    assert_eq!(
        up.matches("CREATE INDEX idx_posts_body").count(),
        1,
        "the index is created exactly once: {up}"
    );
    let rename = up.find("RENAME TO posts").expect("rename present");
    let index = up
        .find("CREATE INDEX idx_posts_body ON posts (body);")
        .expect("index recreated");
    assert!(
        index > rename,
        "the index is recreated as part of the rebuild, after the rename: {up}"
    );
}

#[test]
fn sqlite_rebuild_copies_only_surviving_columns() {
    let mut legacy = col("legacy", ColumnType::Text);
    legacy.nullable = true;
    let baseline = sqlite_table(
        "posts",
        vec![col("views", ColumnType::Int32), legacy.clone()],
        vec![],
    );
    let desired = sqlite_table("posts", vec![col("views", ColumnType::Int64)], vec![]);
    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![
            SchemaChange::AlterColumnType {
                table: "posts".to_owned(),
                column: "views".to_owned(),
                from: ColumnType::Int32,
                to: ColumnType::Int64,
            },
            SchemaChange::DropColumn {
                table: "posts".to_owned(),
                column: legacy,
            },
        ],
    };
    let ctx = SchemaContext::from_tables(
        std::slice::from_ref(&desired),
        std::slice::from_ref(&baseline),
    );
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");
    assert!(
        up.contains("INSERT INTO posts__autumn_new (id, views)\n    SELECT id, views FROM posts;"),
        "copies only the surviving columns: {up}"
    );
    // Match the column definition, not bare `legacy`: `PRAGMA legacy_alter_table` contains it.
    assert!(
        !up.contains("legacy TEXT"),
        "dropped column is absent from the recreated shape: {up}"
    );
}

#[test]
fn sqlite_rebuild_preserves_parser_invisible_baseline_default() {
    // The parser sees neither the baseline `'draft'` default nor the CHECK, and the plan has no
    // change for them. Building the recreate from `baseline + deltas` preserves both.
    let mut status_baseline = col("status", ColumnType::Text);
    status_baseline.default = Some(ColumnDefault::Sql("'draft'".to_owned()));
    let mut baseline = sqlite_table(
        "posts",
        vec![col("views", ColumnType::Int32), status_baseline],
        vec![],
    );
    baseline.checks.push(CheckConstraint {
        name: None,
        expression: "length(status) > 0".to_owned(),
    });

    // No `status` default and no CHECK; the `views` widening triggers the rebuild.
    let desired = sqlite_table(
        "posts",
        vec![
            col("views", ColumnType::Int64),
            col("status", ColumnType::Text),
        ],
        vec![],
    );

    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![SchemaChange::AlterColumnType {
            table: "posts".to_owned(),
            column: "views".to_owned(),
            from: ColumnType::Int32,
            to: ColumnType::Int64,
        }],
    };
    let ctx = SchemaContext::from_tables(
        std::slice::from_ref(&desired),
        std::slice::from_ref(&baseline),
    );

    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");
    assert!(
        up.contains("status TEXT NOT NULL DEFAULT 'draft'"),
        "the parser-invisible baseline default is preserved in the recreate: {up}"
    );
    assert!(
        up.contains("CHECK (length(status) > 0)"),
        "the parser-invisible baseline CHECK is preserved in the recreate: {up}"
    );
}

#[test]
fn sqlite_rebuild_without_context_is_a_clear_error() {
    let (plan, _ctx) = sqlite_rebuild_fixture();
    let err = emit_up_sql(&plan).unwrap_err();
    assert!(
        matches!(err, EmitError::SqliteRebuildUnsupported { .. }),
        "missing-context rebuild is a clear error: {err:?}"
    );
    assert!(
        err.to_string().contains("emit_up_sql_with_context"),
        "the error directs the caller to the context-aware entry: {err}"
    );
}

#[test]
fn sqlite_rebuild_refuses_on_staging_name_collision() {
    // A real `posts__autumn_new` table would be clobbered by the rebuild's staging table.
    let (plan, ctx) = sqlite_rebuild_fixture();
    let collider = sqlite_table(
        "posts__autumn_new",
        vec![col("body", ColumnType::Text)],
        vec![],
    );
    let mut ctx = ctx;
    ctx.desired.insert(collider.name.clone(), collider.clone());
    ctx.baseline.insert(collider.name.clone(), collider);

    let err = emit_up_sql_with_context(&plan, &ctx).unwrap_err();
    assert!(
        matches!(err, EmitError::SqliteRebuildUnsupported { .. }),
        "staging-name collision is refused: {err:?}"
    );
    assert!(
        err.to_string().contains("posts__autumn_new") && err.to_string().contains("collides"),
        "the error names the colliding staging table: {err}"
    );
}

#[test]
fn sqlite_rebuild_preserves_rows_on_real_sqlite() {
    // Applies the UP rebuild to a real in-memory SQLite DB.
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    #[derive(QueryableByName)]
    struct PostRow {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        id: i64,
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        views: i64,
        #[diesel(sql_type = diesel::sql_types::Text)]
        body: String,
    }

    // `PRAGMA foreign_key_check` REPORTS violation rows (child table / rowid /
    // parent / fkid); an empty result set means no violations.
    #[derive(QueryableByName)]
    struct FkViolation {
        #[diesel(sql_type = diesel::sql_types::Text, column_name = "table")]
        _child_table: String,
    }

    // `PRAGMA integrity_check` returns a single `TEXT` row; a clean DB reports `ok`.
    #[derive(QueryableByName)]
    struct IntegrityRow {
        #[diesel(sql_type = diesel::sql_types::Text, column_name = "integrity_check")]
        status: String,
    }

    let mut conn = SqliteConnection::establish(":memory:").expect("open in-memory sqlite");
    conn.batch_execute(
        "CREATE TABLE posts (\n    id INTEGER PRIMARY KEY AUTOINCREMENT,\n    \
             views INTEGER NOT NULL,\n    body TEXT NOT NULL\n);\n\
             INSERT INTO posts (views, body) VALUES (3, 'hello'), (7, 'world');",
    )
    .expect("seed the original table");

    let (plan, ctx) = sqlite_rebuild_fixture();
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");
    conn.batch_execute(&up)
        .expect("apply the generated rebuild");

    let rows: Vec<PostRow> = diesel::sql_query("SELECT id, views, body FROM posts ORDER BY id")
        .load(&mut conn)
        .expect("query the rebuilt table");
    assert_eq!(rows.len(), 2, "both rows survived the rebuild");
    assert_eq!(
        (rows[0].id, rows[0].views, rows[0].body.as_str()),
        (1, 3, "hello")
    );
    assert_eq!(
        (rows[1].id, rows[1].views, rows[1].body.as_str()),
        (2, 7, "world")
    );

    // `PRAGMA foreign_key_check` returns violation rows instead of raising. Read them:
    // `batch_execute` discards the rows and would pass on a violation.
    let violations: Vec<FkViolation> = diesel::sql_query("PRAGMA foreign_key_check")
        .load(&mut conn)
        .expect("run PRAGMA foreign_key_check");
    assert!(
        violations.is_empty(),
        "foreign_key_check reported {} violation row(s)",
        violations.len()
    );

    let integrity: Vec<IntegrityRow> = diesel::sql_query("PRAGMA integrity_check")
        .load(&mut conn)
        .expect("run PRAGMA integrity_check");
    assert_eq!(integrity.len(), 1, "integrity_check returns one row");
    assert_eq!(integrity[0].status, "ok", "integrity_check is clean");
}

#[test]
fn sqlite_rebuild_survives_dependent_view() {
    // A view on the rebuilt table makes the post-DROP `RENAME` fail under the default
    // `legacy_alter_table=OFF`, so the rebuild wraps the rename in `legacy_alter_table=ON`,
    // which skips view validation. This runs inside a transaction, as diesel does, to show
    // the pragma is not a mid-transaction no-op like `foreign_keys`.
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    #[derive(QueryableByName)]
    struct ViewRow {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        id: i64,
        #[diesel(sql_type = diesel::sql_types::Text)]
        body: String,
    }

    let mut conn = SqliteConnection::establish(":memory:").expect("open in-memory sqlite");
    conn.batch_execute(
        "CREATE TABLE posts (\n    id INTEGER PRIMARY KEY AUTOINCREMENT,\n    \
             views INTEGER NOT NULL,\n    body TEXT NOT NULL\n);\n\
             INSERT INTO posts (views, body) VALUES (3, 'hello');\n\
             CREATE VIEW posts_v AS SELECT id, body FROM posts;",
    )
    .expect("seed the original table and a dependent view");

    let (plan, ctx) = sqlite_rebuild_fixture();
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");

    conn.transaction::<_, diesel::result::Error, _>(|conn| conn.batch_execute(&up))
        .expect("the rebuild applies inside a transaction with a dependent view present");

    let rows: Vec<ViewRow> = diesel::sql_query("SELECT id, body FROM posts_v ORDER BY id")
        .load(&mut conn)
        .expect("the dependent view is still queryable after the rebuild");
    assert_eq!(rows.len(), 1, "the view still resolves one row");
    assert_eq!((rows[0].id, rows[0].body.as_str()), (1, "hello"));
}

#[test]
fn sqlite_rebuild_uuid_pk_emits_no_sequence_preservation() {
    // Sequence preservation applies only to `BigSerial` (`AUTOINCREMENT`) PKs. A `Uuid` PK has
    // no `sqlite_sequence` row.
    let uuid_table = |name: &str| -> Table {
        let mut t = Table::new(name, Backend::Sqlite);
        let mut id = col("id", ColumnType::Uuid);
        id.primary_key = true;
        t.primary_key.push("id".to_owned());
        t.columns.push(id);
        t.columns.push(col("body", ColumnType::Text));
        t
    };
    let baseline = uuid_table("posts");
    let desired = uuid_table("posts");
    // Without the `gen_random_uuid()` default this is not the `IdKind::Uuid` shape; either way
    // it is not an autoincrement PK.
    assert!(
        single_pk_column(&desired).is_none(),
        "a default-less UUID PK is not the IdKind::Uuid convention shape"
    );
    for leg in [RebuildLeg::Up, RebuildLeg::Down] {
        let sql = render_sqlite_rebuild("posts", &desired, &baseline, leg, &[], &[]);
        assert!(
            !sql.contains("sqlite_sequence"),
            "no sqlite_sequence statements for a Uuid PK ({leg:?}): {sql}"
        );
        assert!(
            !sql.contains("_autumn_seq_"),
            "no high-water temp table for a Uuid PK ({leg:?}): {sql}"
        );
    }
}

#[test]
fn sqlite_rebuild_preserves_autoincrement_sequence() {
    // Seed ids 1..5 and delete 2..5 (the high-water stays 5). After the rebuild, a new row
    // must get id 6, not a reused id.
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    #[derive(QueryableByName)]
    struct BigRow {
        #[diesel(sql_type = diesel::sql_types::BigInt, column_name = "v")]
        v: i64,
    }

    // `PRAGMA integrity_check` returns a single `TEXT` row; a clean DB reports `ok`.
    #[derive(QueryableByName)]
    struct IntegrityRow {
        #[diesel(sql_type = diesel::sql_types::Text, column_name = "integrity_check")]
        status: String,
    }

    let mut conn = SqliteConnection::establish(":memory:").expect("open in-memory sqlite");
    conn.batch_execute(
        "CREATE TABLE posts (\n    id INTEGER PRIMARY KEY AUTOINCREMENT,\n    \
             views INTEGER NOT NULL,\n    body TEXT NOT NULL\n);\n\
             INSERT INTO posts (views, body) VALUES \
             (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e');",
    )
    .expect("seed five rows -> ids 1..5");

    let seq: Vec<BigRow> =
        diesel::sql_query("SELECT seq AS v FROM sqlite_sequence WHERE name = 'posts'")
            .load(&mut conn)
            .expect("read sqlite_sequence");
    assert_eq!(seq.len(), 1, "sqlite_sequence has a row for posts");
    assert_eq!(seq[0].v, 5, "high-water is 5 before the delete");

    conn.batch_execute("DELETE FROM posts WHERE id > 1;")
        .expect("delete ids 2..5");

    let (plan, ctx) = sqlite_rebuild_fixture();
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");
    conn.batch_execute(&up)
        .expect("apply the generated rebuild");

    conn.batch_execute("INSERT INTO posts (views, body) VALUES (9, 'new');")
        .expect("insert a new row after the rebuild");
    let max: Vec<BigRow> = diesel::sql_query("SELECT MAX(id) AS v FROM posts")
        .load(&mut conn)
        .expect("max id after rebuild");
    assert_eq!(
        max[0].v, 6,
        "the next id after the rebuild does not reuse a deleted id"
    );

    let survivors: Vec<BigRow> = diesel::sql_query("SELECT COUNT(*) AS v FROM posts WHERE id = 1")
        .load(&mut conn)
        .expect("count id=1");
    assert_eq!(survivors[0].v, 1, "the surviving id=1 row is intact");

    let integrity: Vec<IntegrityRow> = diesel::sql_query("PRAGMA integrity_check")
        .load(&mut conn)
        .expect("run PRAGMA integrity_check");
    assert_eq!(integrity.len(), 1, "integrity_check returns one row");
    assert_eq!(integrity[0].status, "ok", "integrity_check is clean");
}

#[test]
fn sqlite_rebuild_skips_sequence_when_source_not_autoincrement() {
    // The copy source is not AUTOINCREMENT, so there is no high-water to keep. SQLite creates
    // `sqlite_sequence` lazily, so reading it on a DB without an AUTOINCREMENT table fails
    // with `no such table: sqlite_sequence`.
    use diesel::connection::SimpleConnection as _;
    use diesel::{Connection as _, RunQueryDsl as _, SqliteConnection};

    #[derive(diesel::QueryableByName)]
    struct BigRow {
        #[diesel(sql_type = diesel::sql_types::BigInt, column_name = "v")]
        v: i64,
    }

    let int32_pk_table = |name: &str| -> Table {
        let mut t = Table::new(name, Backend::Sqlite);
        let mut id = col("id", ColumnType::Int32);
        id.primary_key = true;
        t.primary_key.push("id".to_owned());
        t.columns.push(id);
        t.columns.push(col("views", ColumnType::Int32));
        t.columns.push(col("body", ColumnType::Text));
        t
    };
    let baseline = int32_pk_table("posts");
    let mut desired = int32_pk_table("posts");
    desired.columns[0].ty = ColumnType::Int64;

    assert!(
        !matches!(single_pk_column(&baseline), Some((_, IdKind::BigSerial))),
        "the baseline (copy source) PK is Int32, not BigSerial"
    );
    assert!(
        matches!(single_pk_column(&desired), Some((_, IdKind::BigSerial))),
        "the target PK resolves to BigSerial"
    );

    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![SchemaChange::AlterColumnType {
            table: "posts".to_owned(),
            column: "id".to_owned(),
            from: ColumnType::Int32,
            to: ColumnType::Int64,
        }],
    };
    let ctx = SchemaContext::from_tables(
        std::slice::from_ref(&desired),
        std::slice::from_ref(&baseline),
    );
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");

    assert!(
        !up.contains("sqlite_sequence"),
        "no sqlite_sequence statements when the source is not AUTOINCREMENT:\n{up}"
    );
    assert!(
        !up.contains("_autumn_seq_"),
        "no high-water temp table when the source is not AUTOINCREMENT:\n{up}"
    );

    // No `AUTOINCREMENT`, so `sqlite_sequence` does not exist.
    let mut conn = SqliteConnection::establish(":memory:").expect("open in-memory sqlite");
    conn.batch_execute(
        "CREATE TABLE posts (\n    id INTEGER PRIMARY KEY,\n    \
             views INTEGER NOT NULL,\n    body TEXT NOT NULL\n);\n\
             INSERT INTO posts (id, views, body) VALUES (1, 9, 'a');",
    )
    .expect("seed a non-AUTOINCREMENT table");

    conn.batch_execute(&up)
        .expect("apply the generated rebuild");

    let survivors: Vec<BigRow> =
        diesel::sql_query("SELECT COUNT(*) AS v FROM posts WHERE id = 1 AND views = 9")
            .load(&mut conn)
            .expect("count the surviving row");
    assert_eq!(
        survivors[0].v, 1,
        "the seeded id=1 row survives the rebuild"
    );
}

#[test]
fn sqlite_create_table_and_add_column_render() {
    // CreateTable + a nullable AddColumn are within the portable `SQLite` subset.
    let mut t = Table::new("posts", Backend::Sqlite);
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    t.columns.push(col("body", ColumnType::Text));
    let mut bio = col("bio", ColumnType::Text);
    bio.nullable = true;
    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![
            SchemaChange::CreateTable(t),
            SchemaChange::AddColumn {
                table: "posts".to_owned(),
                column: bio,
            },
        ],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("id INTEGER PRIMARY KEY AUTOINCREMENT"),
        "sqlite PK: {up}"
    );
    assert!(up.contains("ADD COLUMN bio TEXT NULL"), "{up}");
}

// -- #2598: the SQLite decimal CHECK on the declarative lane -------------

const PRICE: ColumnType = ColumnType::Decimal {
    precision: 10,
    scale: 2,
};

/// The generator's `CHECK` for `price decimal{10,2}`: the one builder both
/// lanes share.
fn price_check() -> String {
    crate::generate::schema_edit::sqlite_decimal_check("price", 10, 2)
}

/// `CREATE TABLE` and `ADD COLUMN` on `SQLite` put the generator's decimal
/// `CHECK` on the column, byte for byte. Postgres gets `NUMERIC` and no
/// `CHECK`.
#[test]
fn sqlite_decimal_column_renders_the_generator_check() {
    let table = sqlite_table("products", vec![col("price", PRICE)], vec![]);
    let mut cost = col("cost", PRICE);
    cost.nullable = true;
    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![
            SchemaChange::CreateTable(table.clone()),
            SchemaChange::AddColumn {
                table: "products".to_owned(),
                column: cost,
            },
        ],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains(&format!("    price TEXT NOT NULL {}", price_check())),
        "CREATE TABLE carries the generator CHECK: {up}"
    );
    let cost_check = crate::generate::schema_edit::sqlite_decimal_check("cost", 10, 2);
    assert!(
        up.contains(&format!("ADD COLUMN cost TEXT NULL {cost_check};")),
        "ADD COLUMN carries the generator CHECK: {up}"
    );

    let mut pg_table = table;
    pg_table.backend = Backend::Postgres;
    let pg = emit_create_table(&pg_table, Backend::Postgres);
    assert!(pg.contains("price NUMERIC(10,2) NOT NULL"), "{pg}");
    assert!(!pg.contains("CHECK"), "Postgres needs no CHECK: {pg}");
}

/// The baseline and the model for the rebuild tests. `DROP NOT NULL` on
/// `views` is the change: `SQLite` applies it only with a rebuild. `price`
/// and the nullable `cost` are decimals with different shapes.
fn decimal_rebuild_tables(price: ColumnType, cost: ColumnType) -> (Table, Table) {
    let mut cost_col = col("cost", cost);
    cost_col.nullable = true;
    let baseline = sqlite_table(
        "products",
        vec![
            col("views", ColumnType::Int64),
            col("price", price),
            cost_col,
        ],
        vec![],
    );
    let mut views = col("views", ColumnType::Int64);
    views.nullable = true;
    let mut cost_want = col(
        "cost",
        ColumnType::Decimal {
            precision: 5,
            scale: 0,
        },
    );
    cost_want.nullable = true;
    let desired = sqlite_table(
        "products",
        vec![views, col("price", PRICE), cost_want],
        vec![],
    );
    (baseline, desired)
}

/// The up SQL and the down SQL of the plan from `baseline` to `desired`.
fn rebuild_legs(baseline: &Table, desired: &Table, changes: usize) -> [(&'static str, String); 2] {
    let plan = diff_schema(
        std::slice::from_ref(baseline),
        &parsed(vec![desired.clone()], vec![]),
        DiffOptions::default(),
    );
    assert_eq!(plan.changes.len(), changes, "{:?}", plan.changes);
    let ctx = SchemaContext::from_tables(
        std::slice::from_ref(desired),
        std::slice::from_ref(baseline),
    );
    [
        (
            "up",
            emit_up_sql_with_context(&plan, &ctx).expect("emit up"),
        ),
        (
            "down",
            emit_down_sql_with_context(&plan, &ctx).expect("emit down"),
        ),
    ]
}

/// A rebuild for a different change keeps the decimal `CHECK` of each
/// column. `--dev-url` and `schema pull` read a decimal column as `TEXT`.
/// Then the model gives the precision and scale, and the SQL tells the user
/// that the rebuild adds the `CHECK`.
#[test]
fn sqlite_rebuild_keeps_the_desired_decimal_check() {
    let cost = ColumnType::Decimal {
        precision: 5,
        scale: 0,
    };
    let cost_check = crate::generate::schema_edit::sqlite_decimal_check("cost", 5, 0);
    for (price, cost, text_baseline) in [
        (PRICE, cost, false),
        (ColumnType::Text, ColumnType::Text, true),
    ] {
        let (baseline, desired) = decimal_rebuild_tables(price, cost.clone());
        for (leg, sql) in rebuild_legs(&baseline, &desired, 1) {
            assert!(
                sql.contains(&format!("    price TEXT NOT NULL {}", price_check())),
                "the {leg} rebuild keeps the `price` CHECK: {sql}"
            );
            assert!(
                sql.contains(&format!("    cost TEXT NULL {cost_check}")),
                "the {leg} rebuild keeps the `cost` CHECK: {sql}"
            );
            assert_eq!(
                    sql.contains(
                        "-- autumn-safety: this recreate writes a new decimal CHECK for column(s) price, cost."
                    ),
                    text_baseline,
                    "the {leg} rebuild tells the user only when it adds a CHECK: {sql}"
                );
        }
    }
}

/// On `SQLite`, a different decimal precision or scale is a type change.
/// Both are `TEXT`, but the `CHECK` is different. The up leg writes the new
/// `CHECK`, and the down leg writes the old `CHECK` again.
#[test]
fn sqlite_decimal_shape_change_is_a_type_change() {
    let old = ColumnType::Decimal {
        precision: 12,
        scale: 2,
    };
    let old_check = crate::generate::schema_edit::sqlite_decimal_check("price", 12, 2);
    let baseline = sqlite_table("products", vec![col("price", old)], vec![]);
    let desired = sqlite_table("products", vec![col("price", PRICE)], vec![]);
    let [(_, up), (_, down)] = rebuild_legs(&baseline, &desired, 1);
    assert!(up.contains(&price_check()), "{up}");
    assert!(!up.contains(&old_check), "{up}");
    assert!(down.contains(&old_check), "{down}");
    assert!(!down.contains(&price_check()), "{down}");
    for sql in [&up, &down] {
        assert!(
            sql.contains("writes a new decimal CHECK for column(s) price."),
            "the SQL does not tell the user about the new CHECK: {sql}"
        );
    }
}

/// A decimal column that the parser skipped (a bad `#[decimal_shape]`) has
/// no desired precision and scale. The rebuild refuses: a `CHECK` from the
/// baseline values can be wrong, and a `TEXT` baseline gives no `CHECK`.
#[test]
fn sqlite_rebuild_refuses_a_skipped_decimal_column() {
    let stale = ColumnType::Decimal {
        precision: 12,
        scale: 2,
    };
    let skipped = SchemaDiagnostic {
        rust_type: "rust_decimal::Decimal".to_owned(),
        ..diag("Product", "products", "price")
    };
    for baseline_ty in [stale, ColumnType::Text] {
        let baseline = sqlite_table(
            "products",
            vec![col("views", ColumnType::Int64), col("price", baseline_ty)],
            vec![],
        );
        let mut views = col("views", ColumnType::Int64);
        views.nullable = true;
        let desired = parsed(
            vec![sqlite_table("products", vec![views], vec![])],
            vec![skipped.clone()],
        );
        let plan = diff_schema(
            std::slice::from_ref(&baseline),
            &desired,
            DiffOptions::default(),
        );
        let ctx = SchemaContext::from_tables(&desired.tables, std::slice::from_ref(&baseline))
            .with_skipped_decimals(&desired);
        for result in [
            emit_up_sql_with_context(&plan, &ctx),
            emit_down_sql_with_context(&plan, &ctx),
        ] {
            let err = result.expect_err("the rebuild did not refuse");
            assert!(
                matches!(err, EmitError::SqliteRebuildUnsupported { .. }),
                "{err:?}"
            );
            assert!(err.to_string().contains("`price`"), "{err}");
        }
    }
}

/// A column that the parser skipped for a different reason (an enum) does
/// not block the rebuild.
#[test]
fn sqlite_rebuild_allows_a_skipped_non_decimal_column() {
    let baseline = sqlite_table(
        "products",
        vec![
            col("views", ColumnType::Int64),
            col("status", ColumnType::Text),
        ],
        vec![],
    );
    let mut views = col("views", ColumnType::Int64);
    views.nullable = true;
    let desired = parsed(
        vec![sqlite_table("products", vec![views], vec![])],
        vec![SchemaDiagnostic {
            rust_type: "ProductStatus".to_owned(),
            ..diag("Product", "products", "status")
        }],
    );
    let plan = diff_schema(
        std::slice::from_ref(&baseline),
        &desired,
        DiffOptions::default(),
    );
    let ctx = SchemaContext::from_tables(&desired.tables, std::slice::from_ref(&baseline))
        .with_skipped_decimals(&desired);
    emit_up_sql_with_context(&plan, &ctx).expect("emit up");
    emit_down_sql_with_context(&plan, &ctx).expect("emit down");
}

/// The model precision and scale replace only a baseline type of the same
/// storage class. A real type change (`INTEGER` to `TEXT`) keeps the
/// baseline type in the down leg.
#[test]
fn sqlite_rebuild_down_leg_keeps_a_changed_column_type() {
    let baseline = sqlite_table("products", vec![col("price", ColumnType::Int64)], vec![]);
    let desired = sqlite_table("products", vec![col("price", PRICE)], vec![]);
    let [(_, up), (_, down)] = rebuild_legs(&baseline, &desired, 1);
    assert!(up.contains(&price_check()), "the up leg has no CHECK: {up}");
    assert!(up.contains("writes a new decimal CHECK"), "{up}");
    assert!(down.contains("    price INTEGER NOT NULL"), "{down}");
    assert!(!down.contains("CHECK"), "the down leg has a CHECK: {down}");
}

/// `ADD COLUMN` with the decimal `CHECK` applies to a table with rows, and
/// the new column then rejects what the `CHECK` rejects.
#[test]
fn sqlite_add_decimal_column_applies_on_real_sqlite() {
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    let mut conn = SqliteConnection::establish(":memory:").expect("in-memory sqlite");
    conn.batch_execute(
        "CREATE TABLE products (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL);\n\
             INSERT INTO products (title) VALUES ('a'), ('b');",
    )
    .expect("seed");
    let mut price = col("price", PRICE);
    price.nullable = true;
    let up = emit_up_sql(&MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![SchemaChange::AddColumn {
            table: "products".to_owned(),
            column: price,
        }],
    })
    .expect("emit");
    conn.batch_execute(&up).expect("apply ADD COLUMN");
    let insert = |conn: &mut SqliteConnection, value: &str| {
        conn.batch_execute(&format!(
            "INSERT INTO products (title, price) VALUES ('c', {value});"
        ))
        .is_ok()
    };
    assert!(insert(&mut conn, "'19.99'"), "the CHECK rejects '19.99'");
    assert!(insert(&mut conn, "NULL"), "the CHECK rejects NULL");
    for value in crate::generate::schema_edit::SQLITE_DECIMAL_10_2_REJECTS {
        assert!(
            !insert(&mut conn, &format!("'{value}'")),
            "the CHECK accepts '{value}'"
        );
    }
    assert!(
        !insert(&mut conn, "x'31392e3939'"),
        "the CHECK accepts a blob"
    );
}

#[test]
fn sqlite_add_not_null_without_default_is_unsupported() {
    let plan = MigrationPlan {
        backend: Backend::Sqlite,
        changes: vec![SchemaChange::AddColumn {
            table: "posts".to_owned(),
            column: col("title", ColumnType::Text),
        }],
    };
    assert!(matches!(
        emit_up_sql(&plan).unwrap_err(),
        EmitError::UnsupportedOnBackend { .. }
    ));
}

#[test]
fn down_drops_fk_column_before_dropping_referenced_table() {
    // Desired adds a `target` table and a nullable `posts.target_id` FK to it. The down leg
    // must drop the column before the table, or the rollback is unappliable.
    let baseline = vec![posts_with(vec![])];

    let mut target_id = col("target_id", ColumnType::Int64);
    target_id.nullable = true;
    target_id.references = Some(ForeignKey::new("target", "id"));
    let desired_posts = posts_with(vec![target_id]);

    let mut target = Table::new("target", Backend::Postgres);
    let mut tid = col("id", ColumnType::Int64);
    tid.primary_key = true;
    target.primary_key.push("id".to_owned());
    target.columns.push(tid);

    let desired = parsed(vec![desired_posts, target], vec![]);
    let plan = diff_schema(&baseline, &desired, DEFAULT_OPTS);
    guard_plan(&plan, DEFAULT_OPTS).expect("emittable");
    let down = emit_down_sql(&plan).expect("emit down");

    let drop_col = down
        .find("ALTER TABLE posts DROP COLUMN target_id")
        .expect("down drops the FK column");
    let drop_table = down
        .find("DROP TABLE target")
        .expect("down drops the referenced table");
    assert!(
        drop_col < drop_table,
        "DROP COLUMN target_id must precede DROP TABLE target:\n{down}"
    );
}

#[test]
fn over_long_fkey_constraint_name_is_bounded_not_refused() {
    // An FK-constraint name over 63 bytes is truncated and hashed to a valid identifier, the
    // same name in the up ADD and the down DROP.
    let table = "a".repeat(40);
    let column = "b".repeat(40);
    let raw = format!("{table}_{column}_fkey");
    assert!(
        raw.len() > PG_MAX_IDENTIFIER_BYTES,
        "the raw name is over the limit"
    );

    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddForeignKey {
            table,
            column,
            foreign_key: ForeignKey::new("targets", "id"),
        }],
    };
    guard_plan(&plan, DEFAULT_OPTS).expect("the length guard no longer refuses a bounded FK name");

    let bounded = bounded_pg_identifier(&raw);
    assert!(
        bounded.len() <= PG_MAX_IDENTIFIER_BYTES,
        "the bounded name fits the limit: {bounded}"
    );
    assert_ne!(bounded, raw, "the over-long name is actually shortened");

    let up = emit_up_sql(&plan).expect("emit up");
    let down = emit_down_sql(&plan).expect("emit down");
    assert!(
        up.contains(&format!("ADD CONSTRAINT {bounded} ")),
        "up uses the bounded name: {up}"
    );
    assert!(
        down.contains(&format!("DROP CONSTRAINT {bounded};")),
        "down uses the SAME bounded name: {down}"
    );
}

#[test]
fn short_fkey_constraint_name_is_unchanged() {
    // A normal (short) FK-constraint name passes through unchanged, so Postgres
    // output stays byte-stable.
    assert_eq!(
        bounded_pg_identifier("posts_author_id_fkey"),
        "posts_author_id_fkey"
    );
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddForeignKey {
            table: "posts".to_owned(),
            column: "author_id".to_owned(),
            foreign_key: ForeignKey::new("users", "id"),
        }],
    };
    let up = emit_up_sql(&plan).expect("emit up");
    assert!(
        up.contains(
            "ADD CONSTRAINT posts_author_id_fkey FOREIGN KEY (author_id) REFERENCES users(id);"
        ),
        "{up}"
    );
    let down = emit_down_sql(&plan).expect("emit down");
    assert!(
        down.contains("DROP CONSTRAINT posts_author_id_fkey;"),
        "{down}"
    );
}

#[test]
fn describe_plan_lists_each_change() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![
            SchemaChange::CreateTable(posts_with(vec![])),
            SchemaChange::AddColumn {
                table: "posts".to_owned(),
                column: col("body", ColumnType::Text),
            },
        ],
    };
    let text = describe_plan(&plan);
    assert!(text.contains("postgres"), "names the backend: {text}");
    assert!(text.contains("2 change(s)"), "counts changes: {text}");
    assert!(text.contains("CREATE TABLE posts"), "{text}");
    assert!(text.contains("ADD COLUMN posts.body"), "{text}");
}

// -- referential and type-change guards ----------------------------------

/// Finding A: dropping a table while a RETAINED table still holds a baseline
/// FK to it emits an unappliable `DROP TABLE`. Must be refused — even under
/// `--allow-destructive` (that flag permits losing the dropped table's own
/// data, not breaking another table's referential integrity).
#[test]
fn drop_table_with_retained_inbound_fk_is_refused_even_with_allow_destructive() {
    // baseline: users (dropped) + posts (retained) with posts.user_id → users.
    let users = Table::new("users", Backend::Postgres);
    let mut user_fk = col("user_id", ColumnType::Int64);
    user_fk.references = Some(ForeignKey::new("users", "id"));
    let posts = posts_ref_table("posts", user_fk);
    let baseline = vec![users, posts.clone()];
    // desired keeps posts unchanged; users is gone.
    let plan = diff_schema(&baseline, &parsed(vec![posts], vec![]), ALLOW);
    let err = guard_plan(&plan, ALLOW)
        .expect_err("retained posts.user_id → users blocks DROP TABLE users");
    let msg = err.to_string();
    assert!(
        msg.contains("users") && msg.contains("posts.user_id"),
        "names the dropped table and the retained referencer: {msg}"
    );
}

/// Documented limitation: the slice-2 parser cannot see a
/// generated `#[belongs_to(...)]` association FK — a `<name>_id: i64` column is
/// lifted as a plain `Int64` with `references: None` and NO diagnostic — so an
/// invisible inbound association FK on a *retained* table cannot be detected
/// offline, and this engine emits an unchecked `DROP TABLE` for it. A precise
/// guard is impossible without schema introspection (a future slice); a blanket
/// refuse-all-drops would make the common case useless. Instead every emitted
/// `DROP TABLE` carries an advisory `-- autumn-safety:` comment naming this gap.
/// This test pins that advisory (no behavioral test is possible for the
/// invisible case — by definition the engine has no signal for it). The
/// *visible*-FK protection is unaffected — see
/// `drop_table_with_retained_inbound_fk_is_refused_even_with_allow_destructive`
/// above, which still refuses a drop blocked by an observable `references`.
#[test]
fn drop_table_emits_invisible_association_fk_advisory() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::DropTable(posts_with(vec![]))],
    };
    guard_plan(&plan, ALLOW).expect("a plain DROP TABLE (no visible inbound FK) is allowed");
    let up = emit_up_sql(&plan).expect("emit up");
    assert!(
        up.contains("-- autumn-safety:")
            && up.contains("#[belongs_to(...)]")
            && up.contains("the offline snapshot cannot see"),
        "the DROP TABLE carries the invisible-association-FK advisory: {up}"
    );
    let advisory = up.find("-- autumn-safety:").expect("advisory present");
    let stmt = up.find("DROP TABLE posts;").expect("statement present");
    assert!(
        advisory < stmt,
        "advisory comment precedes the DROP TABLE: {up}"
    );
}

/// Finding A: a self-referential FK on the dropped table does NOT block its
/// own drop, and neither does an FK from another table that is also dropped.
#[test]
fn drop_table_self_ref_and_co_dropped_ref_do_not_block() {
    // users has a self-FK (parent_id → users) and is dropped alone.
    let mut parent = col("parent_id", ColumnType::Int64);
    parent.references = Some(ForeignKey::new("users", "id"));
    let users = posts_ref_table("users", parent);
    let plan = diff_schema(&[users], &parsed(vec![], vec![]), ALLOW);
    guard_plan(&plan, ALLOW).expect("self-referential FK goes away with the table");
}

/// Round 3 / Finding Y: a DESIRED-side FK to a table being dropped in the
/// same plan is refused. Drop `users` while adding `posts.author_id ->
/// users`; the emitted `CREATE TABLE posts ... REFERENCES users` would depend
/// on the dropped `users`, so PG rejects. The round-2 baseline-only guard
/// missed this — only desired-side references catch it.
#[test]
fn desired_side_fk_to_dropped_table_is_refused() {
    // baseline: users (managed, no inbound FK). desired: users gone, new
    // posts.author_id -> users.
    let users = Table::new("users", Backend::Postgres);
    let mut author_fk = col("author_id", ColumnType::Int64);
    author_fk.references = Some(ForeignKey::new("users", "id"));
    let posts = posts_ref_table("posts", author_fk);
    let plan = diff_schema(&[users], &parsed(vec![posts], vec![]), ALLOW);
    let err =
        guard_plan(&plan, ALLOW).expect_err("new posts.author_id -> users blocks DROP TABLE users");
    let msg = err.to_string();
    assert!(
        msg.contains("users") && msg.contains("posts.author_id"),
        "names the dropped table and the desired-side referencer: {msg}"
    );
}

/// Round 3 / Finding Y control: a desired-side FK pointing at a RETAINED
/// table is NOT a blocker even while an unrelated table is dropped — only
/// references to a *dropped* table are refused (no over-refusal).
#[test]
fn desired_side_fk_to_retained_table_is_allowed() {
    // baseline: users (retained) + stale (dropped). desired: users retained,
    // stale gone, new posts.author_id -> users (a retained table).
    let users = Table::new("users", Backend::Postgres);
    let stale = Table::new("stale", Backend::Postgres);
    let mut author_fk = col("author_id", ColumnType::Int64);
    author_fk.references = Some(ForeignKey::new("users", "id"));
    let posts = posts_ref_table("posts", author_fk);
    let plan = diff_schema(
        &[users.clone(), stale],
        &parsed(vec![users, posts], vec![]),
        ALLOW,
    );
    guard_plan(&plan, ALLOW)
        .expect("FK to a retained table is fine even while another table is dropped");
}

/// Finding B: a non-implicit type change (`TEXT` → `INTEGER`) has no implicit
/// PG cast, so a bare `ALTER COLUMN ... TYPE` is unappliable. Must be refused
/// (needs a manual `USING`), regardless of `--allow-destructive`.
#[test]
fn non_implicit_type_conversion_is_refused() {
    let base = vec![posts_with(vec![col("views", ColumnType::Text)])];
    let want = parsed(
        vec![posts_with(vec![col("views", ColumnType::Int32)])],
        vec![],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    let err = guard_plan(&plan, ALLOW).expect_err("TEXT→INTEGER needs a USING clause");
    let msg = err.to_string();
    assert!(
        msg.contains("USING") && msg.contains("views"),
        "explains the USING requirement and names the column: {msg}"
    );
}

/// Finding B: an implicit widening (`Int32` → `Int64`, i.e. int4 → int8) IS
/// emittable as a bare `ALTER COLUMN ... TYPE` — the classifier must not
/// over-refuse.
#[test]
fn implicit_widening_type_conversion_is_allowed() {
    let base = vec![posts_with(vec![col("views", ColumnType::Int32)])];
    let want = parsed(
        vec![posts_with(vec![col("views", ColumnType::Int64)])],
        vec![],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    guard_plan(&plan, DEFAULT_OPTS).expect("Int32→Int64 is an implicit widening");
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE posts ALTER COLUMN views TYPE BIGINT;"),
        "emits the bare ALTER TYPE for the widening: {up}"
    );
}

/// Finding S: a type change on a **referencing** FK column
/// (`posts.account_id` → `accounts.id`, widened `Int32` → `Int64`) is an
/// implicit widening the round-2 classifier ALLOWS, but PG rejects
/// `ALTER COLUMN ... TYPE` on a column bound by an FK. Must be refused (no
/// override) — the bare ALTER is unappliable.
#[test]
fn type_change_on_referencing_fk_column_is_refused() {
    let accounts = posts_ref_table("accounts", col("name", ColumnType::Text));
    let mut fk_base = col("account_id", ColumnType::Int32);
    fk_base.references = Some(ForeignKey::new("accounts", "id"));
    let base = vec![accounts.clone(), posts_with(vec![fk_base])];
    let mut fk_want = col("account_id", ColumnType::Int64);
    fk_want.references = Some(ForeignKey::new("accounts", "id"));
    let want = parsed(vec![accounts, posts_with(vec![fk_want])], vec![]);
    let plan = diff_schema(&base, &want, ALLOW);
    let err = guard_plan(&plan, ALLOW)
        .expect_err("type change on a referencing FK column is unappliable");
    let msg = err.to_string();
    assert!(
        msg.contains("posts.account_id") && msg.contains("foreign-key"),
        "names the FK column and the FK reason: {msg}"
    );
}

/// Finding S: a type change on a **referenced key** column (`accounts.id`
/// widened `Int32` → `Int64`) while a retained `posts.account_id` → `accounts`
/// FK survives is likewise refused — PG rejects altering the referenced key
/// while the inbound FK exists, and this engine cannot drop+recreate it.
#[test]
fn type_change_on_referenced_key_column_is_refused() {
    // accounts.id: Int32 → Int64 (PK unchanged, so no PrimaryKeyChange).
    let mut acc_id_base = col("id", ColumnType::Int32);
    acc_id_base.primary_key = true;
    let mut accounts_base = Table::new("accounts", Backend::Postgres);
    accounts_base.primary_key.push("id".to_owned());
    accounts_base.columns.push(acc_id_base);

    let mut acc_id_want = col("id", ColumnType::Int64);
    acc_id_want.primary_key = true;
    let mut accounts_want = Table::new("accounts", Backend::Postgres);
    accounts_want.primary_key.push("id".to_owned());
    accounts_want.columns.push(acc_id_want);

    let mut fk = col("account_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new("accounts", "id"));
    let posts = posts_ref_table("posts", fk);

    let base = vec![accounts_base, posts.clone()];
    let want = parsed(vec![accounts_want, posts], vec![]);
    let plan = diff_schema(&base, &want, ALLOW);
    let err = guard_plan(&plan, ALLOW)
        .expect_err("type change on a referenced key column is unappliable");
    let msg = err.to_string();
    assert!(
        msg.contains("accounts.id") && msg.contains("foreign-key"),
        "names the referenced key column and the FK reason: {msg}"
    );
}

/// Finding S control: an implicit widening on a **plain** (non-FK) column
/// still emits the bare `ALTER COLUMN ... TYPE` — the FK guard must not
/// over-refuse.
#[test]
fn type_change_on_plain_column_still_allowed() {
    let base = vec![posts_with(vec![col("views", ColumnType::Int32)])];
    let want = parsed(
        vec![posts_with(vec![col("views", ColumnType::Int64)])],
        vec![],
    );
    let plan = diff_schema(&base, &want, DEFAULT_OPTS);
    guard_plan(&plan, DEFAULT_OPTS).expect("plain-column widening is not FK-bound");
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE posts ALTER COLUMN views TYPE BIGINT;"),
        "emits the bare ALTER TYPE for the plain-column widening: {up}"
    );
}

/// A `users(id)` table for the `SQLite` FK-type-change fixtures.
fn sqlite_users_table() -> Table {
    let mut t = Table::new("users", Backend::Sqlite);
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    t
}

/// A `posts(id, author_id -> users.id)` `SQLite` table whose `author_id` FK
/// column carries `ty`, for the `SQLite` FK-type-change fixtures.
fn sqlite_posts_with_author(ty: ColumnType) -> Table {
    let mut t = Table::new("posts", Backend::Sqlite);
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    let mut author = col("author_id", ty);
    author.nullable = true;
    author.references = Some(ForeignKey::new("users", "id"));
    t.columns.push(author);
    t
}

/// The `SQLite` counterpart to `type_change_on_referencing_fk_column_is_refused`:
/// the FK-bound-type-change guard is `Postgres`-only, so on `SQLite` an FK
/// column's type change (`posts.author_id` `Int64` → `Text`, still
/// `REFERENCES users(id)`) is NOT refused — it flows to the table-recreate,
/// which applies the new type, preserves the inline `REFERENCES`, and emits the
/// FK type-consistency advisory naming the column. (A GENUINE cross-affinity-class
/// change is used because on `SQLite` a same-class change like `Int32` → `Int64`
/// is now a no-op — both are `INTEGER` affinity — see the affinity-aware
/// comparison in [`column_types_equivalent`].) The `Postgres` plan with an int4→
/// int8 change still refuses with `TypeChangeOnForeignKeyColumn` (the backend
/// contrast).
#[test]
fn sqlite_fk_column_type_change_recreates_with_advisory() {
    let baseline = vec![
        sqlite_users_table(),
        sqlite_posts_with_author(ColumnType::Int64),
    ];
    let desired = vec![
        sqlite_users_table(),
        sqlite_posts_with_author(ColumnType::Text),
    ];
    let plan = diff_schema(&baseline, &parsed(desired.clone(), vec![]), ALLOW);

    assert_eq!(plan.backend, Backend::Sqlite);
    assert!(
        plan.changes.iter().any(|c| matches!(
            c,
            SchemaChange::AlterColumnType { table, column, to, .. }
                if table == "posts" && column == "author_id" && *to == ColumnType::Text
        )),
        "the real AlterColumnType (→ Text) rides in the plan: {:?}",
        plan.changes
    );
    assert!(
        plan.changes.iter().any(|c| matches!(
            c,
            SchemaChange::AlterColumnTypeBlockedByFk { table, column }
                if table == "posts" && column == "author_id"
        )),
        "the FK-bound type-change marker is still recorded: {:?}",
        plan.changes
    );

    // The FK type-change refusal is Postgres-only.
    guard_plan(&plan, ALLOW)
        .expect("SQLite FK-column type change flows to the table recreate, not a refusal");

    let ctx = SchemaContext::from_tables(&desired, &baseline);
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit sqlite rebuild");
    assert!(
        up.contains("author_id TEXT NULL REFERENCES users(id)"),
        "the recreate expresses author_id with its (changed) type and keeps the \
             inline REFERENCES: {up}"
    );
    assert!(
        up.contains(
            "-- autumn-safety: foreign-key column(s) author_id have their type \
                 changed by this recreate; SQLite does not enforce that they still \
                 match the referenced key's type, so ensure the referenced column \
                 stays type-compatible (Postgres rejects this change outright, which \
                 is why it is emitted only for SQLite)."
        ),
        "emits the FK type-consistency advisory naming the column: {up}"
    );
    // The down leg carries it too.
    let down = emit_down_sql_with_context(&plan, &ctx).expect("emit sqlite down rebuild");
    assert!(
        down.contains("-- autumn-safety: foreign-key column(s) author_id have their type"),
        "the down rebuild also carries the FK type-consistency advisory: {down}"
    );

    // Postgres refuses the same change.
    let mut users_pg = Table::new("users", Backend::Postgres);
    let mut uid = col("id", ColumnType::Int64);
    uid.primary_key = true;
    users_pg.primary_key.push("id".to_owned());
    users_pg.columns.push(uid);
    let mut author_base = col("author_id", ColumnType::Int32);
    author_base.nullable = true;
    author_base.references = Some(ForeignKey::new("users", "id"));
    let mut author_want = col("author_id", ColumnType::Int64);
    author_want.nullable = true;
    author_want.references = Some(ForeignKey::new("users", "id"));
    let pg_baseline = vec![users_pg.clone(), posts_with(vec![author_base])];
    let pg_desired = parsed(vec![users_pg, posts_with(vec![author_want])], vec![]);
    let pg_plan = diff_schema(&pg_baseline, &pg_desired, ALLOW);
    let err =
        guard_plan(&pg_plan, ALLOW).expect_err("Postgres still refuses the FK-column type change");
    assert!(
        matches!(
            err,
            DiffError::TypeChangeOnForeignKeyColumn { ref table, ref column }
                if table == "posts" && column == "author_id"
        ),
        "Postgres refuses with TypeChangeOnForeignKeyColumn: {err:?}"
    );
}

/// An ordinary `SQLite` rebuild (no FK-bound type change) must NOT carry the FK
/// type-consistency advisory — the line is emitted only when a blocked marker
/// for that table is present.
#[test]
fn sqlite_plain_rebuild_omits_fk_type_advisory() {
    // A plain (non-FK) column widening on `posts` triggers a table rebuild but
    // no `AlterColumnTypeBlockedByFk` marker.
    let mut base = Table::new("posts", Backend::Sqlite);
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    base.primary_key.push("id".to_owned());
    base.columns.push(id);
    base.columns.push(col("views", ColumnType::Int32));
    let mut want = base.clone();
    want.columns[1].ty = ColumnType::Int64;

    let baseline = vec![base];
    let desired = vec![want];
    let plan = diff_schema(&baseline, &parsed(desired.clone(), vec![]), ALLOW);
    let ctx = SchemaContext::from_tables(&desired, &baseline);
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit sqlite rebuild");
    assert!(
        !up.contains("foreign-key column(s)"),
        "a rebuild with no FK-type-change marker carries no FK advisory: {up}"
    );
}

/// A real in-memory `SQLite` database applies the generated FK-column-type-change
/// recreate without error and the seeded referencing row survives.
#[test]
fn sqlite_fk_column_type_change_recreate_applies_in_memory() {
    use diesel::connection::SimpleConnection as _;
    use diesel::{Connection as _, RunQueryDsl as _, SqliteConnection};

    #[derive(diesel::QueryableByName)]
    struct BigRow {
        #[diesel(sql_type = diesel::sql_types::BigInt, column_name = "v")]
        v: i64,
    }
    #[derive(diesel::QueryableByName)]
    struct FkRow {
        #[diesel(sql_type = diesel::sql_types::Text, column_name = "table")]
        table: String,
    }

    let baseline = vec![
        sqlite_users_table(),
        sqlite_posts_with_author(ColumnType::Int32),
    ];
    let desired = vec![
        sqlite_users_table(),
        sqlite_posts_with_author(ColumnType::Int64),
    ];
    let plan = diff_schema(&baseline, &parsed(desired.clone(), vec![]), ALLOW);
    guard_plan(&plan, ALLOW).expect("SQLite FK-column type change is emittable");
    let ctx = SchemaContext::from_tables(&desired, &baseline);
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");

    let mut conn = SqliteConnection::establish(":memory:").expect("open in-memory sqlite");
    conn.batch_execute(
        "CREATE TABLE users (\n    id INTEGER PRIMARY KEY AUTOINCREMENT\n);\n\
             CREATE TABLE posts (\n    id INTEGER PRIMARY KEY AUTOINCREMENT,\n    \
             author_id BIGINT NULL REFERENCES users(id)\n);\n\
             INSERT INTO users (id) VALUES (1);\n\
             INSERT INTO posts (id, author_id) VALUES (1, 1);",
    )
    .expect("seed the referenced + referencing tables and a row");

    // One transaction, as diesel runs a migration.
    conn.transaction::<_, diesel::result::Error, _>(|conn| conn.batch_execute(&up))
        .expect("apply the FK-column-type-change recreate in a transaction");

    let survivors: Vec<BigRow> =
        diesel::sql_query("SELECT COUNT(*) AS v FROM posts WHERE id = 1 AND author_id = 1")
            .load(&mut conn)
            .expect("count the surviving row");
    assert_eq!(
        survivors[0].v, 1,
        "the seeded post row survives the FK-column type-change recreate"
    );

    let fks: Vec<FkRow> = diesel::sql_query("PRAGMA foreign_key_list(posts)")
        .load(&mut conn)
        .expect("read posts foreign keys");
    assert!(
        fks.iter().any(|f| f.table == "users"),
        "the recreate preserves the posts.author_id -> users foreign key"
    );
}

/// Finding R: dropping a retained table's FK column AND its referenced table in
/// the SAME plan is a valid combined cleanup — `up_ordered` emits every
/// `DROP COLUMN` (which removes the FK constraint) before every `DROP TABLE`,
/// so `DROP COLUMN posts.user_id` runs before `DROP TABLE users`. The
/// inbound-FK guard must NOT over-refuse it under `--allow-destructive`.
#[test]
fn drop_fk_column_and_target_table_together_is_allowed_with_allow_destructive() {
    let users = Table::new("users", Backend::Postgres);
    let mut user_fk = col("user_id", ColumnType::Int64);
    user_fk.references = Some(ForeignKey::new("users", "id"));
    let baseline = vec![users, posts_with(vec![user_fk])];
    // desired: users gone, posts.user_id dropped.
    let desired = parsed(vec![posts_with(vec![])], vec![]);
    let plan = diff_schema(&baseline, &desired, ALLOW);
    guard_plan(&plan, ALLOW).expect("co-dropping the FK column and its target table is valid SQL");
    let up = emit_up_sql(&plan).expect("emit");
    let drop_col = up
        .find("DROP COLUMN user_id")
        .expect("emits DROP COLUMN user_id");
    let drop_tbl = up.find("DROP TABLE users").expect("emits DROP TABLE users");
    assert!(
        drop_col < drop_tbl,
        "DROP COLUMN posts.user_id must precede DROP TABLE users:\n{up}"
    );
}

/// Finding C: two managed tables both dropped, `audit_logs.account_id` →
/// `accounts`. Lexically `accounts` < `audit_logs`, so a naive order would
/// `DROP TABLE accounts` (referenced) before `audit_logs` (referencing) → PG
/// rejects. Drops must be REVERSE-topological (referencing first); the down
/// leg recreates FORWARD (referenced first).
#[test]
fn drop_tables_reverse_topologically_ordered_by_fk() {
    let accounts = posts_ref_table("accounts", col("name", ColumnType::Text));
    let mut acct_fk = col("account_id", ColumnType::Int64);
    acct_fk.references = Some(ForeignKey::new("accounts", "id"));
    let audit = posts_ref_table("audit_logs", acct_fk);
    let baseline = vec![accounts, audit];
    let plan = diff_schema(&baseline, &parsed(vec![], vec![]), ALLOW);
    guard_plan(&plan, ALLOW).expect("both dropped — no retained inbound reference");

    let up = emit_up_sql(&plan).expect("emit");
    let referenced = up.find("DROP TABLE accounts").expect("accounts dropped");
    let referencing = up
        .find("DROP TABLE audit_logs")
        .expect("audit_logs dropped");
    assert!(
        referencing < referenced,
        "drop referencing `audit_logs` before referenced `accounts`: {up}"
    );

    let down = emit_down_sql(&plan).expect("emit");
    let d_referenced = down.find("CREATE TABLE accounts").expect("down accounts");
    let d_referencing = down
        .find("CREATE TABLE audit_logs")
        .expect("down audit_logs");
    assert!(
        d_referenced < d_referencing,
        "down recreates referenced `accounts` before referencing `audit_logs`: {down}"
    );
}

/// Finding C: a cycle among dropped tables is refused (reuses the existing
/// `CyclicTableDependencies` error), never emitted as unorderable SQL.
#[test]
fn drop_tables_fk_cycle_is_refused() {
    let mut a_b = col("b_id", ColumnType::Int64);
    a_b.references = Some(ForeignKey::new("b", "id"));
    let table_a = posts_ref_table("a", a_b);
    let mut b_a = col("a_id", ColumnType::Int64);
    b_a.references = Some(ForeignKey::new("a", "id"));
    let table_b = posts_ref_table("b", b_a);
    let plan = diff_schema(&[table_a, table_b], &parsed(vec![], vec![]), ALLOW);
    // The inbound-FK guard skips co-dropped referencers, so the cycle surfaces at emission.
    guard_plan(&plan, ALLOW).expect("co-dropped tables never trip the inbound guard");
    let err = emit_up_sql(&plan).unwrap_err();
    let EmitError::CyclicTableDependencies { tables } = &err else {
        panic!("expected CyclicTableDependencies, got {err:?}");
    };
    assert_eq!(
        *tables,
        vec!["a".to_owned(), "b".to_owned()],
        "names the cycle"
    );
}

// -- rollback restores a cascade-dropped retained index ------------------

/// The `index_depends_on_column` contract: dependency is EXACT `columns`
/// membership (the introspected `pg_depend` set), never a `definition`-text
/// scan. A column name that merely appears in the `definition` string — e.g.
/// as a string literal in a partial-index predicate — is NOT a dependency, so
/// the projection can't wrongly prune an index Postgres actually keeps.
#[test]
fn index_dependency_detection_is_exact_column_membership() {
    // The predicate's string literal mentions `email`, but the `pg_depend` set is just `id`.
    let partial = Index {
        name: "t_id_email_kind".to_owned(),
        columns: vec!["id".to_owned()],
        unique: false,
        definition: Some("CREATE INDEX t_id_email_kind ON t (id) WHERE kind = 'email'".to_owned()),
        is_partial: false,
        key_columns: Vec::new(),
    };
    assert!(
        !index_depends_on_column(&partial, "email", Backend::Postgres),
        "a column name in a definition string literal is NOT a dependency (no false positive)"
    );
    assert!(
        index_depends_on_column(&partial, "id", Backend::Postgres),
        "the true dependent column (in `columns`) IS a dependency"
    );

    // An expression index carrying its exact `pg_depend` dependent set.
    let expr = Index {
        name: "u_lower_email".to_owned(),
        columns: vec!["email".to_owned()],
        unique: false,
        definition: Some("CREATE INDEX u_lower_email ON users (lower(email))".to_owned()),
        is_partial: false,
        key_columns: Vec::new(),
    };
    assert!(
        index_depends_on_column(&expr, "email", Backend::Postgres),
        "the expression-referenced `email` is captured in `columns`"
    );
    assert!(
        !index_depends_on_column(&expr, "mail", Backend::Postgres),
        "a column absent from `columns` is not a dependency"
    );

    let plain = Index {
        name: "u_email".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: None,
        is_partial: false,
        key_columns: Vec::new(),
    };
    assert!(
        index_depends_on_column(&plain, "email", Backend::Postgres),
        "columns membership counts as a dependency"
    );
}

/// On `SQLite` a retained partial/expression index records only its KEY columns in
/// `columns`, so a WHERE-predicate / key-expression column is detected via a
/// word-bounded `definition` scan — otherwise dropping it would orphan the index
/// and `SQLite` rejects the `DROP COLUMN`.
#[test]
fn sqlite_index_dependency_includes_predicate_and_expression_columns() {
    // A partial index whose KEY is `email` but whose predicate references
    // `deleted_at` (only in the definition text, NOT in `columns`).
    let partial = Index {
        name: "t_email_active".to_owned(),
        columns: vec!["email".to_owned()],
        unique: false,
        definition: Some(
            "CREATE INDEX t_email_active ON t (email) WHERE deleted_at IS NULL".to_owned(),
        ),
        is_partial: true,
        key_columns: Vec::new(),
    };
    assert!(
        index_depends_on_column(&partial, "deleted_at", Backend::Sqlite),
        "the WHERE-predicate column is a dependency on SQLite (definition scan)"
    );
    assert!(
        index_depends_on_column(&partial, "email", Backend::Sqlite),
        "the key column is still a dependency"
    );
    // Word-bounded: a longer identifier that merely contains the name is NOT a hit.
    assert!(!index_depends_on_column(
        &partial,
        "deleted",
        Backend::Sqlite
    ));
    assert!(!index_depends_on_column(&partial, "at", Backend::Sqlite));
    // Postgres keeps exact `columns` semantics and never scans the definition.
    assert!(!index_depends_on_column(
        &partial,
        "deleted_at",
        Backend::Postgres
    ));
}

#[test]
fn definition_references_column_is_word_bounded_and_case_insensitive() {
    let def = "CREATE INDEX i ON t (email) WHERE Deleted_At IS NULL AND kind = 'deleted_at_x'";
    assert!(definition_references_column(def, "email"));
    assert!(
        definition_references_column(def, "deleted_at"),
        "case-insensitive match against `Deleted_At`"
    );
    // A quoted identifier still matches (quotes are non-word boundaries).
    assert!(definition_references_column(
        "CREATE INDEX i ON t (\"email\")",
        "email"
    ));
    // Substring of a longer token does NOT match.
    assert!(!definition_references_column(
        "CREATE INDEX i ON t (email_verified)",
        "email"
    ));
    assert!(!definition_references_column(def, ""));
}

#[test]
fn drop_column_up_drops_column_and_down_restores_retained_index() {
    // A retained constraint-owned unique index on `email`; the model removes `email`.
    let mut email_col = col("email", ColumnType::Text);
    email_col.nullable = false;
    let mut baseline = posts_ref_table("users", email_col);
    baseline.indexes.push(Index {
        name: "users_email_key".to_owned(),
        columns: vec!["email".to_owned()],
        unique: true,
        definition: Some("CREATE UNIQUE INDEX users_email_key ON users (email)".to_owned()),
        is_partial: false,
        key_columns: Vec::new(),
    });
    let desired = posts_ref_table("users", col("keep", ColumnType::Text));
    let plan = diff_schema(
        std::slice::from_ref(&baseline),
        &parsed(vec![desired.clone()], vec![]),
        ALLOW,
    );
    assert!(
        plan.changes.iter().any(
            |c| matches!(c, SchemaChange::DropColumn { column, .. } if column.name == "email")
        ),
        "plan must drop `email`: {:?}",
        plan.changes
    );
    assert!(
            !plan
                .changes
                .iter()
                .any(|c| matches!(c, SchemaChange::DropIndex { index, .. } if index.name == "users_email_key")),
            "the retained definition index must NOT get a DropIndex: {:?}",
            plan.changes
        );

    let ctx = SchemaContext::from_tables(
        std::slice::from_ref(&desired),
        std::slice::from_ref(&baseline),
    );
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");
    let down = emit_down_sql_with_context(&plan, &ctx).expect("emit down");

    // UP: a bare DROP COLUMN (Postgres cascade-drops the index), never a
    // failing DROP INDEX on the constraint-backed index.
    assert!(
        up.contains("ALTER TABLE users DROP COLUMN email"),
        "up must drop the column: {up}"
    );
    assert!(
        !up.contains("DROP INDEX users_email_key"),
        "up must NOT emit DROP INDEX for the cascade-dropped retained index: {up}"
    );

    // DOWN: re-add the column, THEN recreate the retained index verbatim.
    assert!(
        down.contains("ADD COLUMN email"),
        "down must re-add the column: {down}"
    );
    assert!(
        down.contains("CREATE UNIQUE INDEX users_email_key ON users (email)"),
        "down must restore the cascade-dropped retained index: {down}"
    );
    let readd_at = down.find("ADD COLUMN email").expect("re-add present");
    let index_at = down
        .find("CREATE UNIQUE INDEX users_email_key")
        .expect("index restore present");
    assert!(
        readd_at < index_at,
        "column must be re-added before its dependent index is recreated: {down}"
    );
    assert_eq!(
        down.matches("CREATE UNIQUE INDEX users_email_key").count(),
        1,
        "the single-column retained index must be recreated exactly once: {down}"
    );
}

/// A retained index depending on TWO columns, both dropped, must have its
/// recreation DELAYED until BOTH columns are restored and emitted EXACTLY ONCE
/// (never once per dependent dropped column). Recreating it inline after the
/// first re-add would fail (the second dependent column is still absent) and
/// duplicate the `CREATE INDEX`.
#[test]
fn drop_two_columns_down_restores_multicol_retained_index_once_after_both() {
    // A retained partial expression index depends on both `email` and `tenant_id`.
    let mut baseline = Table::new("users", Backend::Postgres);
    let mut id = col("id", ColumnType::Int64);
    id.primary_key = true;
    baseline.primary_key.push("id".to_owned());
    baseline.columns.push(id);
    baseline.columns.push(col("keep", ColumnType::Text));
    let mut email = col("email", ColumnType::Text);
    email.nullable = false;
    baseline.columns.push(email);
    baseline.columns.push(col("tenant_id", ColumnType::Int64));
    baseline.indexes.push(Index {
        name: "users_active".to_owned(),
        // The exact `pg_depend` dependent set: expression column + predicate
        // column (sorted by name, as introspection records it).
        columns: vec!["email".to_owned(), "tenant_id".to_owned()],
        unique: false,
        definition: Some(
            "CREATE INDEX users_active ON users (lower(email)) WHERE tenant_id IS NOT NULL"
                .to_owned(),
        ),
        is_partial: false,
        key_columns: Vec::new(),
    });

    let mut desired = Table::new("users", Backend::Postgres);
    let mut did = col("id", ColumnType::Int64);
    did.primary_key = true;
    desired.primary_key.push("id".to_owned());
    desired.columns.push(did);
    desired.columns.push(col("keep", ColumnType::Text));

    let plan = diff_schema(
        std::slice::from_ref(&baseline),
        &parsed(vec![desired.clone()], vec![]),
        ALLOW,
    );
    assert_eq!(
        plan.changes
            .iter()
            .filter(|c| matches!(c, SchemaChange::DropColumn { .. }))
            .count(),
        2,
        "plan must drop both columns: {:?}",
        plan.changes
    );
    assert!(
        !plan.changes.iter().any(
            |c| matches!(c, SchemaChange::DropIndex { index, .. } if index.name == "users_active")
        ),
        "the retained definition index must NOT get a DropIndex: {:?}",
        plan.changes
    );

    let ctx = SchemaContext::from_tables(
        std::slice::from_ref(&desired),
        std::slice::from_ref(&baseline),
    );
    let down = emit_down_sql_with_context(&plan, &ctx).expect("emit down");

    // DOWN re-adds BOTH columns and recreates the index EXACTLY ONCE.
    let email_at = down.find("ADD COLUMN email").expect("email re-add present");
    let tenant_at = down
        .find("ADD COLUMN tenant_id")
        .expect("tenant_id re-add present");
    assert_eq!(
        down.matches("CREATE INDEX users_active").count(),
        1,
        "the multi-column retained index must be recreated exactly once (deduped): {down}"
    );
    let index_at = down
        .find("CREATE INDEX users_active")
        .expect("index restore present");
    assert!(
        email_at < index_at && tenant_at < index_at,
        "both dependent columns must be re-added BEFORE the index is recreated: {down}"
    );
}
// -- foreign-key actions (#1975) -------------------------------------------

fn cascade_fk() -> ForeignKey {
    ForeignKey::new("users", "id")
        .with_on_delete(Some(ForeignKeyAction::Cascade))
        .with_on_update(Some(ForeignKeyAction::Restrict))
}

#[test]
fn fk_actions_render_on_add_column() {
    for (backend, ty) in [(Backend::Postgres, "BIGINT"), (Backend::Sqlite, "INTEGER")] {
        let mut author = col("author_id", ColumnType::Int64);
        author.nullable = true;
        author.references = Some(cascade_fk());
        let plan = MigrationPlan {
            backend,
            changes: vec![SchemaChange::AddColumn {
                table: "posts".to_owned(),
                column: author,
            }],
        };
        let up = emit_up_sql(&plan).expect("emit");
        assert!(
            up.contains(&format!(
                "ADD COLUMN author_id {ty} NULL REFERENCES users(id) \
                     ON DELETE CASCADE ON UPDATE RESTRICT;"
            )),
            "{backend:?}: {up}"
        );
    }
}

#[test]
fn fk_actions_render_on_create_table() {
    let mut author = col("author_id", ColumnType::Int64);
    author.references =
        Some(ForeignKey::new("users", "id").with_on_delete(Some(ForeignKeyAction::SetDefault)));
    let plan = diff_schema(
        &[],
        &parsed(vec![posts_with(vec![author])], vec![]),
        DEFAULT_OPTS,
    );
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("author_id BIGINT NOT NULL REFERENCES users(id) ON DELETE SET DEFAULT"),
        "{up}"
    );
}

#[test]
fn fk_actions_render_on_add_foreign_key() {
    let plan = MigrationPlan {
        backend: Backend::Postgres,
        changes: vec![SchemaChange::AddForeignKey {
            table: "posts".to_owned(),
            column: "author_id".to_owned(),
            foreign_key: cascade_fk(),
        }],
    };
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains(
            "FOREIGN KEY (author_id) REFERENCES users(id) ON DELETE CASCADE ON UPDATE RESTRICT;"
        ),
        "{up}"
    );
}

#[test]
fn fk_actions_are_restored_by_the_down_of_a_drop_table() {
    let mut author = col("author_id", ColumnType::Int64);
    author.references = Some(cascade_fk());
    let base = vec![posts_with(vec![author])];
    let plan = diff_schema(&base, &parsed(vec![], vec![]), ALLOW);
    guard_plan(&plan, ALLOW).expect("drop allowed");
    let down = emit_down_sql(&plan).expect("emit down");
    assert!(
        down.contains("REFERENCES users(id) ON DELETE CASCADE ON UPDATE RESTRICT"),
        "{down}"
    );
}

#[test]
fn fk_action_change_is_refused_with_no_override() {
    // The engine has no step that drops the old constraint, so it refuses.
    let mut base_author = col("author_id", ColumnType::Int64);
    base_author.references = Some(ForeignKey::new("users", "id"));
    let mut want_author = col("author_id", ColumnType::Int64);
    want_author.references = Some(cascade_fk());
    let plan = diff_schema(
        &[posts_with(vec![base_author])],
        &parsed(vec![posts_with(vec![want_author])], vec![]),
        DEFAULT_OPTS,
    );
    assert_eq!(
        plan.changes,
        vec![SchemaChange::ForeignKeyChange {
            table: "posts".to_owned(),
            column: "author_id".to_owned(),
            from: "users(id)".to_owned(),
            to: "users(id) ON DELETE CASCADE ON UPDATE RESTRICT".to_owned(),
        }]
    );
    let err = guard_plan(&plan, ALLOW).unwrap_err();
    assert!(matches!(err, DiffError::ForeignKeyChange { .. }), "{err:?}");
    let msg = err.to_string();
    assert!(
        msg.contains("`REFERENCES users(id) ON DELETE CASCADE ON UPDATE RESTRICT`"),
        "{msg}"
    );
    assert!(msg.contains("on_delete = \"cascade\""), "{msg}");
    assert!(
        describe_change(&plan.changes[0]).contains("FOREIGN KEY CHANGE"),
        "the plan label names a change, not a retarget"
    );
}

#[test]
fn sqlite_recreate_keeps_fk_actions() {
    let mut base_posts = sqlite_posts_with_author(ColumnType::Int64);
    base_posts.columns[1].references = Some(cascade_fk());
    let mut want_posts = base_posts.clone();
    // A NOT NULL -> NULL change forces a recreate on SQLite.
    let mut body = col("body", ColumnType::Text);
    base_posts.columns.push(body.clone());
    body.nullable = true;
    want_posts.columns.push(body);
    let baseline = vec![sqlite_users_table(), base_posts];
    let desired = vec![sqlite_users_table(), want_posts];
    let plan = diff_schema(&baseline, &parsed(desired.clone(), vec![]), DEFAULT_OPTS);
    guard_plan(&plan, DEFAULT_OPTS).expect("drop not null is safe");
    let ctx = SchemaContext::from_tables(&desired, &baseline);
    let up = emit_up_sql_with_context(&plan, &ctx).expect("emit sqlite rebuild");
    assert!(
        up.contains(
            "author_id INTEGER NULL REFERENCES users(id) ON DELETE CASCADE ON UPDATE RESTRICT"
        ),
        "{up}"
    );
}
/// The migration runs in a transaction, where `PRAGMA foreign_keys=OFF` has
/// no effect. So `DROP TABLE users` in a rebuild of `users` fires the child
/// actions. The emitter must refuse when a child cascades or sets values.
#[test]
fn sqlite_rebuild_of_a_cascade_target_is_refused() {
    for action in [
        ForeignKeyAction::Cascade,
        ForeignKeyAction::SetNull,
        ForeignKeyAction::SetDefault,
    ] {
        let mut posts = sqlite_posts_with_author(ColumnType::Int64);
        posts.columns[1].references =
            Some(ForeignKey::new("users", "id").with_on_delete(Some(action)));
        let mut base_users = sqlite_users_table();
        base_users.columns.push(col("name", ColumnType::Text));
        let mut want_users = sqlite_users_table();
        let mut name = col("name", ColumnType::Text);
        name.nullable = true;
        want_users.columns.push(name);
        let baseline = vec![base_users, posts.clone()];
        let desired = vec![want_users, posts];
        let plan = diff_schema(&baseline, &parsed(desired.clone(), vec![]), DEFAULT_OPTS);
        guard_plan(&plan, DEFAULT_OPTS).expect("drop not null is safe");
        let ctx = SchemaContext::from_tables(&desired, &baseline);
        for result in [
            emit_up_sql_with_context(&plan, &ctx),
            emit_down_sql_with_context(&plan, &ctx),
        ] {
            let err = result.expect_err("a rebuild must not fire child actions");
            assert!(
                matches!(err, EmitError::SqliteRebuildUnsupported { .. }),
                "{err:?}"
            );
            assert!(err.to_string().contains("posts.author_id"), "{err}");
            assert!(err.to_string().contains(action.sql()), "{err}");
        }
    }
}

/// A `NO ACTION` or `RESTRICT` child does not change rows. The rebuild
/// stays as before.
#[test]
fn sqlite_rebuild_of_a_restrict_target_is_emitted() {
    let mut posts = sqlite_posts_with_author(ColumnType::Int64);
    posts.columns[1].references =
        Some(ForeignKey::new("users", "id").with_on_delete(Some(ForeignKeyAction::Restrict)));
    let mut base_users = sqlite_users_table();
    base_users.columns.push(col("name", ColumnType::Text));
    let mut want_users = sqlite_users_table();
    let mut name = col("name", ColumnType::Text);
    name.nullable = true;
    want_users.columns.push(name);
    let baseline = vec![base_users, posts.clone()];
    let desired = vec![want_users, posts];
    let plan = diff_schema(&baseline, &parsed(desired.clone(), vec![]), DEFAULT_OPTS);
    let ctx = SchemaContext::from_tables(&desired, &baseline);
    emit_up_sql_with_context(&plan, &ctx).expect("a RESTRICT child does not block");
}

/// A typo in an action skips the column. The diff then keeps the column,
/// its foreign key and its index as they are.
#[test]
fn a_bad_action_keeps_the_existing_column() {
    let src = r#"
            #[model(managed)]
            pub struct Post {
                #[id]
                pub id: i64,
                #[references(table = "users", on_delete = "casade")]
                pub author_id: i64,
                #[default]
                pub created_at: chrono::NaiveDateTime,
            }
        "#;
    let desired = crate::schema::parse::parse_model_source(src, Backend::Postgres).expect("parse");
    assert_eq!(desired.diagnostics.len(), 1, "{:?}", desired.diagnostics);
    // The baseline is the same model with a valid FK.
    let valid = src.replace(", on_delete = \"casade\"", "");
    let baseline = crate::schema::parse::parse_model_source(&valid, Backend::Postgres)
        .expect("parse baseline")
        .tables;
    assert!(
        baseline[0]
            .indexes
            .iter()
            .any(|i| i.name == "idx_posts_author_id"),
        "{baseline:?}"
    );
    let plan = diff_schema(&baseline, &desired, DEFAULT_OPTS);
    assert!(
        plan.is_empty(),
        "the skipped column must not change: {plan:?}"
    );
}

/// A self-reference is a child too. The staging table's rows reference
/// the old table, so its `DROP TABLE` would fire the action on them.
#[test]
fn sqlite_rebuild_of_a_self_cascade_table_is_refused() {
    let mut base = sqlite_users_table();
    let mut parent = col("parent_id", ColumnType::Int64);
    parent.nullable = true;
    parent.references =
        Some(ForeignKey::new("users", "id").with_on_delete(Some(ForeignKeyAction::Cascade)));
    base.columns.push(parent);
    base.columns.push(col("name", ColumnType::Text));
    let mut want = base.clone();
    want.columns[2].nullable = true;
    let baseline = vec![base];
    let desired = vec![want];
    let plan = diff_schema(&baseline, &parsed(desired.clone(), vec![]), DEFAULT_OPTS);
    let ctx = SchemaContext::from_tables(&desired, &baseline);
    let err = emit_up_sql_with_context(&plan, &ctx).expect_err("a self cascade must refuse");
    assert!(err.to_string().contains("users.parent_id"), "{err}");
}

/// A `users` table whose `id` key has type `ty`, in `schema`.
fn users_with_id(ty: ColumnType, schema: Option<&str>) -> Table {
    let mut id = col("id", ty);
    id.primary_key = true;
    let mut t = Table::new("users", Backend::Postgres);
    t.primary_key.push("id".to_owned());
    t.columns.push(id);
    t.schema = schema.map(str::to_owned);
    t
}

/// A type change of `users.id`, with one FK from `profiles` to `fk_target`.
fn widen_users_id(fk_target: &str, schema: Option<&str>) -> MigrationPlan {
    let mut fk = col("user_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new(fk_target, "id"));
    let profiles = posts_ref_table("profiles", fk);
    let base = vec![users_with_id(ColumnType::Int32, schema), profiles.clone()];
    let want = parsed(
        vec![users_with_id(ColumnType::Int64, schema), profiles],
        vec![],
    );
    diff_schema(&base, &want, ALLOW)
}

#[test]
fn type_change_is_not_blocked_by_an_fk_to_a_same_named_table_elsewhere() {
    // `profiles` points at external `auth.users`, not at managed `users`.
    let plan = widen_users_id("auth.users", None);
    guard_plan(&plan, ALLOW).expect("the FK points at another table");
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        up.contains("ALTER TABLE users ALTER COLUMN id TYPE BIGINT;"),
        "{up}"
    );
}

#[test]
fn type_change_is_blocked_by_every_spelling_of_an_fk_to_the_table() {
    for (target, schema) in [
        ("users", None),
        ("public.users", None),
        ("users", Some("blog")),
        ("blog.users", Some("blog")),
    ] {
        let plan = widen_users_id(target, schema);
        let err = guard_plan(&plan, ALLOW).expect_err(target);
        assert!(err.to_string().contains("users.id"), "{target}: {err}");
    }
}

#[test]
fn a_qualified_and_a_bare_spelling_of_one_fk_target_are_no_change() {
    // The snapshot spells a modeled `blog.authors` target bare.
    let mut authors = in_schema(posts_with(vec![]), "blog");
    authors.name = "authors".to_owned();
    for (base_target, want_target, schema) in [
        ("authors", "blog.authors", Some("blog")),
        ("blog.authors", "authors", Some("blog")),
        ("authors", "public.authors", None),
    ] {
        let mut parent = authors.clone();
        parent.schema = schema.map(str::to_owned);
        let mut base_fk = col("author_id", ColumnType::Int64);
        base_fk.references = Some(ForeignKey::new(base_target, "id"));
        let mut want_fk = base_fk.clone();
        want_fk.references = Some(ForeignKey::new(want_target, "id"));
        let plan = diff_schema(
            &[parent.clone(), posts_with(vec![base_fk])],
            &parsed(vec![parent, posts_with(vec![want_fk])], vec![]),
            DEFAULT_OPTS,
        );
        assert!(
            plan.is_empty(),
            "{base_target} -> {want_target}: {:?}",
            plan.changes
        );
    }
}

#[test]
fn an_fk_moved_to_a_same_named_table_elsewhere_is_a_change() {
    let mut authors = posts_with(vec![]);
    authors.name = "authors".to_owned();
    let mut base_fk = col("author_id", ColumnType::Int64);
    base_fk.references = Some(ForeignKey::new("authors", "id"));
    let mut want_fk = base_fk.clone();
    want_fk.references = Some(ForeignKey::new("auth.authors", "id"));
    let plan = diff_schema(
        &[authors.clone(), posts_with(vec![base_fk])],
        &parsed(vec![authors, posts_with(vec![want_fk])], vec![]),
        DEFAULT_OPTS,
    );
    assert!(
        plan.changes
            .iter()
            .any(|c| matches!(c, SchemaChange::ForeignKeyChange { .. })),
        "{:?}",
        plan.changes
    );
}

/// `blog.authors`, and public `posts` with an FK to `fk_target`.
fn posts_to_blog_authors(fk_target: &str) -> (Table, Table) {
    let mut authors = in_schema(posts_with(vec![]), "blog");
    authors.name = "authors".to_owned();
    let mut fk = col("author_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new(fk_target, "id"));
    (authors, posts_with(vec![fk]))
}

#[test]
fn a_bare_baseline_fk_target_is_not_resolved_against_a_new_table() {
    // The baseline FK points at an external `authors` that the snapshot does
    // not hold. The model adds a new `blog.authors` and moves the FK to it.
    let (authors, posts) = posts_to_blog_authors("blog.authors");
    let (_, base_posts) = posts_to_blog_authors("authors");
    let plan = diff_schema(&[base_posts], &parsed(vec![authors, posts], vec![]), ALLOW);
    assert!(
        plan.changes
            .iter()
            .any(|c| matches!(c, SchemaChange::ForeignKeyChange { .. })),
        "{:?}",
        plan.changes
    );
}

#[test]
fn create_and_drop_order_follow_a_bare_fk_to_a_schema_table() {
    for target in ["authors", "blog.authors"] {
        let (authors, posts) = posts_to_blog_authors(target);
        let plan = MigrationPlan {
            backend: Backend::Postgres,
            changes: vec![
                SchemaChange::CreateTable(posts.clone()),
                SchemaChange::CreateTable(authors.clone()),
            ],
        };
        let up = emit_up_sql(&plan).expect("emit");
        assert!(
            pos(&up, "CREATE TABLE blog.authors") < pos(&up, "CREATE TABLE posts"),
            "{target}: {up}"
        );
        let plan = MigrationPlan {
            backend: Backend::Postgres,
            changes: vec![
                SchemaChange::DropTable(authors),
                SchemaChange::DropTable(posts),
            ],
        };
        let up = emit_up_sql(&plan).expect("emit");
        assert!(
            pos(&up, "DROP TABLE posts;") < pos(&up, "DROP TABLE blog.authors;"),
            "{target}: {up}"
        );
    }
}

#[test]
fn create_order_follows_a_public_qualified_fk() {
    let mut users = posts_with(vec![]);
    users.name = "users".to_owned();
    let mut fk = col("user_id", ColumnType::Int64);
    fk.references = Some(ForeignKey::new("public.users", "id"));
    let mut accounts = posts_with(vec![fk]);
    accounts.name = "accounts".to_owned();
    let plan = diff_schema(&[], &parsed(vec![accounts, users], vec![]), DEFAULT_OPTS);
    let up = emit_up_sql(&plan).expect("emit");
    assert!(
        pos(&up, "CREATE TABLE users") < pos(&up, "CREATE TABLE accounts"),
        "{up}"
    );
}

#[test]
fn dropping_a_table_with_a_public_qualified_inbound_fk_is_refused() {
    let (mut authors, posts) = posts_to_blog_authors("public.authors");
    authors.schema = None;
    let plan = diff_schema(
        &[authors, posts.clone()],
        &parsed(vec![posts], vec![]),
        ALLOW,
    );
    assert!(guard_plan(&plan, ALLOW).is_err(), "{:?}", plan.changes);
}

#[test]
fn an_unknown_altered_table_counts_as_fk_bound() {
    assert!(column_participates_in_fk(
        "missing",
        "id",
        &[],
        &parsed(vec![], vec![])
    ));
}

fn pos(haystack: &str, needle: &str) -> usize {
    haystack
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not in:\n{haystack}"))
}
