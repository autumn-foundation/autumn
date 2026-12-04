//! The declarative-schema **diff engine** (slice 4 of tracking issue #1975).
//!
//! Given a **desired** state (the app's `#[model]` structs, lifted by the
//! slice-2 [parser](crate::schema::parse)) and a **baseline** (the checked-in,
//! dialect-tagged [snapshot](crate::schema::snapshot) from slice 3), this module
//! computes the pending migration — `desired − baseline` — as a structured
//! [`MigrationPlan`] and renders it as a diesel `up.sql` / `down.sql` pair.
//!
//! It is a **pure, DB-free, IO-free** library module: [`diff_schema`] is a pure
//! function of two in-memory schema states, [`guard_plan`] is a pure policy
//! check, and [`emit_up_sql`] / [`emit_down_sql`] are pure renderers. All IO
//! (loading the snapshot, parsing the models directory, writing the migration
//! files) lives in the command wiring ([`crate::schema::run`]'s `run_diff`), not
//! here.
//!
//! # Conservatism over completeness (the load-bearing rule)
//!
//! The slice-2 parser is a **partial** view of the schema: it documents three
//! gaps it cannot represent — (a) it never fabricates a `CHECK` for an enum
//! column, (b) only an explicit `#[references]` yields a foreign key (association
//! FKs are invisible), and (c) only convention `#[default]`s are recovered. A
//! migration derived from a partial desired state must therefore **never emit a
//! destructive op for a facet the parser simply cannot see** — doing so would
//! delete hand-written constraints that live only in the (richer) baseline.
//!
//! This module encodes that as the deliberate **absence** of `DropCheck`,
//! `DropForeignKey`, and `DropDefault` variants on [`SchemaChange`]: a baseline
//! check / FK / default absent from the desired side is treated as *unknown,
//! retained* — not *removed*. An enum column the parser skipped (recorded as a
//! [`SchemaDiagnostic`](crate::schema::parse::SchemaDiagnostic)) is likewise not
//! dropped. The **accepted trade-off** is that the diff is intentionally
//! conservative and will *miss* a genuine removal of one of those facets; that is
//! preferable to ever destroying parser-invisible or hand-written state. A
//! rename is not a removal: `#[renamed_from]` turns it into a `Rename*` change
//! (see [`crate::schema::rename`]).
//!
//! # Invisible `#[belongs_to(...)]` association foreign keys (offline limitation)
//!
//! The slice-2 parser cannot see a generated `#[belongs_to(...)]` association
//! foreign key: real generator output models it as a plain `<name>_id: i64`
//! column plus a **struct-level** `#[belongs_to(...)]` attribute, and the parser
//! lifts the `i64` field as an ordinary `Int64` column with `references: None` and
//! **no diagnostic** (only an *unresolvable field type* — a generated enum, or an
//! association written as a bare struct-typed field `pub user: User` — records a
//! [`SchemaDiagnostic`](crate::schema::parse::SchemaDiagnostic), and even that
//! carries no target-table). So the diff engine has **no offline signal** for the
//! presence, column, or target of an association FK. This produces two
//! consequences the engine handles conservatively:
//!
//! 1. **Adding a foreign key to a pre-existing column is refused**
//!    ([`DiffError::AddForeignKeyToPreexistingColumn`]). When a column present on
//!    both sides gains an explicit `#[references]` where the baseline recorded
//!    none, the baseline `references: None` is *unknown*, not proof the database
//!    lacks a constraint — the column may already carry an inline `REFERENCES`
//!    named `<table>_<column>_fkey` from the original association-FK generation, so
//!    a fresh `ADD CONSTRAINT <table>_<column>_fkey` would collide and the
//!    migration would not apply. The engine refuses (no override) rather than emit
//!    it; the fix is a manual migration or an authoritative re-snapshot. A
//!    **brand-new** FK column (an `AddColumn` whose `REFERENCES` renders inline) is
//!    safe and is emitted normally — there is no pre-existing constraint to hit.
//!
//! 2. **`DROP TABLE` cannot be checked against invisible inbound association
//!    FKs.** The inbound-reference scan ([`detect_inbound_fk_blocks`]) refuses a
//!    drop whenever a retained table holds a **visible** `references` to the
//!    dropped table (rounds 2/3/5, unchanged and still enforced). But an invisible
//!    `#[belongs_to(...)]` association FK on a retained table produces no
//!    `Column.references` and no diagnostic, so it cannot be detected offline —
//!    the resulting `DROP TABLE` (already `--allow-destructive`-gated) may fail to
//!    apply because the real `<retained>_<col>_fkey` constraint still depends on
//!    the dropped table. A precise guard needs schema introspection (the
//!    `--dev-url` replay gives a baseline that has these FKs); a blanket "refuse every
//!    table drop" would make the common case useless and is deliberately **not**
//!    done. Instead every emitted `DROP TABLE` carries an advisory
//!    `-- autumn-safety:` comment naming this exact gap so the operator verifies
//!    (introspection or a manual FK drop) before applying. This is a documented
//!    limitation of the offline approach, not a bug.
//!
//! # Uniqueness is diffed only through indexes
//!
//! `Column.unique` is treated as informational metadata and is **not** separately
//! diffed. The slice-2 parser always emits a `unique` column together with its
//! `idx_<table>_<field>_unique` unique index, so the index set already carries
//! the uniqueness signal; diffing both would double-count.
//!
//! # Required-column additions need a default
//!
//! Adding a `NOT NULL` column **without a default** to an *existing* table is
//! refused ([`DiffError::RequiredColumnWithoutDefault`]): Postgres validates the
//! constraint against existing rows the instant the column is added, so the
//! `ALTER TABLE ... ADD COLUMN ... NOT NULL` fails on any table that already has
//! rows, and the offline diff engine has no backfill value to synthesize (the
//! safe nullable → backfill → `SET NOT NULL` sequence is a manual multi-step
//! migration). Give the field a `#[default(...)]` (including a synthesized one
//! like `created_at DEFAULT NOW()`) or make it nullable (`Option<...>`). A
//! `NOT NULL`, no-default column inside a brand-new `CreateTable` is fine — the
//! table is empty — and is not refused.
//!
//! Its exact sibling — turning an *existing* nullable column non-null
//! (`SET NOT NULL`) — is refused for the same reason
//! ([`DiffError::SetNotNullRequiresBackfill`]): Postgres validates the
//! constraint against every existing row the instant the `ALTER COLUMN ... SET
//! NOT NULL` runs, so it fails on any pre-existing NULL, and the offline engine
//! has no backfill value to synthesize. The only appliable form would pair a
//! default with a backfill, which is not expressible offline. The inverse
//! (`DROP NOT NULL`, making a column nullable) is always safe and is emitted
//! normally.
//!
//! # Generated identifiers must fit Postgres's 63-byte limit
//!
//! This engine derives some identifiers by unbounded interpolation — the foreign-key
//! constraint name `{table}_{column}_fkey` (`ADD CONSTRAINT` up, `DROP CONSTRAINT`
//! down — both derive it identically, so they always agree) — and emits the
//! parser-provided index names (`idx_<table>_<field>`) verbatim. Postgres silently
//! truncates any identifier to 63 bytes (`NAMEDATALEN - 1`). A generated name over
//! that limit is therefore (a) *silently renamed* on apply, risking a mismatch with
//! hand-written SQL that spells the untruncated name, and (b) a *collision* hazard:
//! if two generated names in the same migration share their first 63 bytes, PG
//! accepts the first `ADD CONSTRAINT`/`CREATE INDEX` and rejects the second as a
//! duplicate relation — an unappliable migration.
//!
//! The **engine-generated FK-constraint name** is purely internal (Postgres would
//! otherwise auto-name the constraint), so it is safe to rename: when
//! `{table}_{column}_fkey` would exceed 63 bytes it is passed through
//! [`bounded_pg_identifier`], which truncates the head and appends a short,
//! deterministic hex suffix (a digest of the full untruncated name) so the result
//! is a valid `≤ 63`-byte identifier. The **same** helper drives both the up
//! `ADD CONSTRAINT` and the down `DROP CONSTRAINT`, and the [`guard_plan`] length
//! check, so all three always agree on the emitted name. A short FK name (the
//! common case) is returned unchanged, so Postgres output is byte-stable.
//!
//! Parser-provided index names (`idx_<table>_<field>`) are **not** truncated — the
//! app spells them elsewhere — so [`guard_plan`] still refuses (no override — the
//! SQL is unappliable, not merely lossy) any Postgres plan that generates an index
//! identifier **longer than 63 bytes**, plus (defensively) any pair of generated
//! names that collide after truncation ([`DiffError::GeneratedIdentifierTooLong`]).
//! The check is **Postgres-only**: `SQLite` has no comparably short identifier
//! limit and does not truncate.
//!
//! # `SQLite` boundary
//!
//! Slice 5 renders both dialects. Postgres emits the direct `ALTER`-family
//! statements; `SQLite` — which has no `ALTER COLUMN TYPE` / `SET`/`DROP NOT NULL`
//! / `SET DEFAULT` / `ADD CHECK` / `ADD CONSTRAINT` — realises those via the
//! **table-recreate** strategy ([`emit_up_sql_with_context`]): `CREATE` a new table
//! with the desired shape, `INSERT .. SELECT` the surviving rows, `DROP` the old
//! table, `RENAME` the new one into place, and recreate the desired indexes,
//! wrapped with `PRAGMA foreign_keys` + a `PRAGMA foreign_key_check`. The recreate
//! needs a table's full desired (up) / baseline (down) shape, which the per-change
//! [`SchemaChange`] deltas do not carry, so it is threaded in via a
//! [`SchemaContext`]; the context-free [`emit_up_sql`] / [`emit_down_sql`] cover
//! Postgres and the portable `SQLite` subset (`CREATE TABLE`, `DROP TABLE`,
//! `ADD COLUMN`, `CREATE`/`DROP INDEX`) and return [`EmitError::SqliteRebuildUnsupported`]
//! if a `SQLite` rebuild is required without the shapes to build it.
//!
//! [`emit_up_sql`]: self::emit::emit_up_sql
//! [`emit_down_sql`]: self::emit::emit_down_sql
//! [`detect_inbound_fk_blocks`]: self::compute::detect_inbound_fk_blocks
//! [`bounded_pg_identifier`]: self::guard::bounded_pg_identifier

use std::collections::BTreeMap;
use std::fmt::Write as _;

use autumn_schema_core::{
    Backend, CheckConstraint, Column, ColumnDefault, ColumnType, Index, Table,
};

use crate::schema::parse::ParsedSchema;
use crate::schema::table_ref::named_schema;

mod compute;
mod emit;
mod guard;
mod order;
mod render;
mod sqlite_rebuild;

pub use self::compute::{diff_schema, index_depends_on_column};
pub use self::emit::{SchemaContext, emit_down_sql_with_context, emit_up_sql_with_context};
pub use self::guard::guard_plan;
pub use self::render::bare_name;

/// The computed migration: an ordered list of structural changes plus the
/// dialect they render against. Deterministic — same inputs ⇒ same plan ⇒ same
/// SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationPlan {
    /// The dialect the plan renders against (its provider-lock).
    pub backend: Backend,
    /// The structural changes, in a stable order.
    pub changes: Vec<SchemaChange>,
}

impl MigrationPlan {
    /// True when there is nothing to migrate (the no-op case).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

/// One structural change. Variants that DROP existing state carry the full
/// baseline object so `down.sql` can reconstruct it; `Alter*` carry both
/// endpoints so the down leg can invert.
///
/// **Deliberately-absent variants (conservatism):** there is no `DropDefault`,
/// no `DropForeignKey`, no `DropCheck`, and no `AlterUnique`. Those would fire on
/// facets the slice-2 parser cannot fully observe, so emitting them risks
/// destroying hand-written state — their absence is the conservatism mechanism,
/// not an oversight (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaChange {
    // ---- renames (`#[renamed_from]`, see [`crate::schema::rename`]) ----
    /// A managed table renamed by a `#[renamed_from]` hint. Not destructive.
    RenameTable {
        /// The old table name.
        from: String,
        /// The new table name.
        to: String,
    },
    /// A column renamed by a `#[renamed_from]` hint. Not destructive.
    RenameColumn {
        /// The table name (after any table rename).
        table: String,
        /// The old column name.
        from: String,
        /// The new column name.
        to: String,
    },
    /// A convention-named index renamed to follow a table or column rename.
    RenameIndex {
        /// The table name (after any table rename).
        table: String,
        /// The old index name.
        from: String,
        /// The index with its new name (`SQLite` recreates it from this shape).
        index: Index,
    },
    /// A table whose schema the engine cannot apply safely: it moved to another
    /// schema, one name sits in two schemas, or `SQLite` has no schemas. A
    /// non-emittable marker: [`guard_plan`] refuses it, with no override.
    TableSchemaConflict {
        /// The table name.
        table: String,
        /// Why the schema cannot apply.
        reason: String,
    },
    /// A `#[renamed_from]` hint that the engine cannot apply safely. A
    /// non-emittable marker: [`guard_plan`] refuses it, with no override.
    RenameConflict {
        /// The table the hint is on.
        table: String,
        /// Why the hint cannot apply.
        reason: String,
    },

    // ---- table level ----
    /// A managed table present in the desired state but not the baseline.
    CreateTable(Table),
    /// A managed table present in the baseline but not the desired state.
    /// DESTRUCTIVE; carries the full baseline [`Table`] so `down.sql` can rebuild
    /// it.
    DropTable(Table),

    // ---- column level (keyed on column NAME, never position) ----
    /// A column present in the desired table but not the baseline.
    AddColumn {
        /// The owning table name.
        table: String,
        /// The new column.
        column: Column,
    },
    /// A column present in the baseline table but not the desired one.
    /// DESTRUCTIVE; carries the full baseline [`Column`] so `down.sql` can re-add
    /// it.
    DropColumn {
        /// The owning table name.
        table: String,
        /// The baseline column being dropped.
        column: Column,
    },
    /// A same-named column whose logical type changed.
    AlterColumnType {
        /// The owning table name.
        table: String,
        /// The column name.
        column: String,
        /// The baseline type (for the down leg).
        from: ColumnType,
        /// The desired type.
        to: ColumnType,
    },
    /// A same-named column that gained a `NOT NULL` constraint.
    SetNotNull {
        /// The owning table name.
        table: String,
        /// The column name.
        column: String,
    },
    /// A same-named column that dropped its `NOT NULL` constraint.
    DropNotNull {
        /// The owning table name.
        table: String,
        /// The column name.
        column: String,
    },
    /// A same-named column whose default was set or changed. Carries the baseline
    /// default so the down leg can restore or drop it.
    SetDefault {
        /// The owning table name.
        table: String,
        /// The column name.
        column: String,
        /// The desired default.
        to: ColumnDefault,
        /// The baseline default, if any (for the down leg).
        from: Option<ColumnDefault>,
    },
    /// An explicit foreign key added as a **standalone** `ADD CONSTRAINT ...
    /// FOREIGN KEY` statement.
    ///
    /// Not currently produced by [`diff_schema`]: a **new** FK column renders its
    /// `REFERENCES` inline in the `ADD COLUMN`, and adding an FK to a
    /// **pre-existing** column is refused (see
    /// [`SchemaChange::AddForeignKeyToExistingColumn`] — the parser cannot see a
    /// generated association FK, so it cannot prove the constraint is absent). The
    /// variant and its renderer are retained for the future slice that can observe
    /// FK constraints reliably (schema introspection / a shadow-DB oracle) and can
    /// therefore safely emit a standalone FK add on an existing column.
    #[allow(dead_code)]
    AddForeignKey {
        /// The owning table name.
        table: String,
        /// The column name.
        column: String,
        /// The referenced table/column.
        foreign_key: autumn_schema_core::ForeignKey,
    },

    // ---- index / check level (add/remove by NAME) ----
    /// A secondary index present in the desired table but not the baseline.
    AddIndex {
        /// The owning table name.
        table: String,
        /// The new index.
        index: Index,
    },
    /// A secondary index present in the baseline table but not the desired one.
    /// Carries the full baseline [`Index`] so `down.sql` can recreate it. Not in
    /// the destructive tier (it drops no rows).
    DropIndex {
        /// The owning table name.
        table: String,
        /// The baseline index being dropped.
        index: Index,
    },
    /// A `CHECK` constraint present in the desired table but not the baseline.
    /// (There is deliberately no `DropCheck` — see the module docs.)
    AddCheck {
        /// The owning table name.
        table: String,
        /// The new check constraint.
        check: CheckConstraint,
    },

    /// A managed both-present table whose primary key differs. A non-emittable
    /// marker: [`guard_plan`] refuses any plan containing it (with no override),
    /// so it never reaches the emitters in the command flow. It exists so the
    /// plan-only `guard_plan` signature can detect the change — a PK migration is
    /// exotic, backend-divergent, and out of scope for this slice.
    PrimaryKeyChange {
        /// The table whose primary key changed.
        table: String,
    },

    /// A column whose existing foreign key changed its target or its
    /// `ON DELETE` / `ON UPDATE` action. For example, `author_id` changes from
    /// `users(id)` to `accounts(id)`. [`guard_plan`] refuses each plan that
    /// contains this marker. No flag overrides it.
    ///
    /// It exists because a conservative engine cannot safely retarget an FK: it
    /// has no `DropForeignKey` variant to remove the baseline constraint (whose
    /// name is PG's default `<table>_<column>_fkey`), so blindly emitting an
    /// `AddForeignKey` would collide on that constraint name and the migration
    /// would fail. Retargeting an FK is deferred (a later slice can drop+recreate
    /// once it can observe FK constraints reliably); until then it is refused.
    ForeignKeyChange {
        /// The owning table name.
        table: String,
        /// The column whose FK target changed.
        column: String,
        /// The baseline key, for example `users(id) ON DELETE CASCADE`.
        from: String,
        /// The desired key.
        to: String,
    },

    /// A same-named column whose `GENERATED … AS IDENTITY` clause changed between
    /// two authoritative introspections — e.g. the live database dropped the
    /// identity (`GENERATED ALWAYS AS IDENTITY` → a plain column) or flipped its
    /// generation (`ALWAYS` ↔ `BY DEFAULT`). A non-emittable marker: [`guard_plan`]
    /// refuses any plan containing it (with **no override**).
    ///
    /// It exists so an identity-generation change surfaces as real drift in the
    /// introspection diff (doctor's `database-schema-drift` and `pull --dry-run`)
    /// instead of being silently ignored — changing an identity clause requires
    /// `ADD`/`DROP`/`SET GENERATED …`, an exotic, out-of-scope operation this slice
    /// does not auto-emit (mirroring the serial-PK id-generation refusal). It is
    /// produced **only** in an authoritative diff (`definitions_authoritative`):
    /// the model parser cannot express an identity clause, so in a model diff a
    /// desired `identity: None` is "unknown, retained" (never drift), exactly like a
    /// baseline `definition` index the DSL cannot describe.
    IdentityChange {
        /// The owning table name.
        table: String,
        /// The column whose identity clause changed.
        column: String,
    },

    /// A managed table is dropped while a **retained** table still holds a
    /// baseline foreign key pointing at it (e.g. drop `users` while
    /// `posts.user_id REFERENCES users(id)` survives). A non-emittable marker:
    /// [`guard_plan`] refuses any plan containing it, with **no override** — even
    /// `--allow-destructive` cannot permit it, because that flag authorizes losing
    /// the dropped table's own data, not silently breaking another table's
    /// referential integrity (PG rejects the bare `DROP TABLE`, and this engine has
    /// no `DropForeignKey` variant to clear the constraint first). Self-referential
    /// FKs and FKs from a table that is itself being dropped do **not** produce
    /// this marker — those constraints go away with their table.
    DropTableBlockedByInboundFk {
        /// The table being dropped.
        table: String,
        /// The retained table whose FK references the dropped table.
        referencing_table: String,
        /// The column on `referencing_table` carrying the blocking FK.
        referencing_column: String,
    },

    /// A same-named column whose logical type changed *and* which participates in
    /// a foreign-key constraint that this engine cannot drop and recreate — either
    /// the column is itself a referencing FK column, or another retained table has
    /// a baseline FK targeting it. A non-emittable marker: [`guard_plan`] refuses
    /// any plan containing it with **no override**, because Postgres rejects
    /// `ALTER COLUMN ... TYPE` on a column bound by an FK constraint, and this
    /// engine has no `DropForeignKey`/re-add path to clear it first. It sits on top
    /// of the [`DiffError::NonImplicitTypeConversion`] guard, catching even the
    /// implicit widenings (`int4`→`int8`, `float4`→`float8`) that guard allows.
    AlterColumnTypeBlockedByFk {
        /// The owning table name.
        table: String,
        /// The column whose type change is blocked by an FK constraint.
        column: String,
    },

    /// A **pre-existing** baseline column (present on both sides) that gained an
    /// explicit `#[references]` where the baseline recorded no foreign key. A
    /// non-emittable marker: [`guard_plan`] refuses any plan containing it (with
    /// **no override**).
    ///
    /// It exists because the slice-2 parser cannot see a generated
    /// `#[belongs_to(...)]` association FK — a `<name>_id: i64` column is parsed as
    /// a plain `Int64` with `references: None`, producing *no* diagnostic. So a
    /// baseline `references: None` on a pre-existing column is **unknown**, not
    /// proof the database has no constraint: the column may already carry an inline
    /// `REFERENCES` constraint named `<table>_<column>_fkey` from the original
    /// association-FK generation. Emitting `AddForeignKey` would
    /// `ADD CONSTRAINT <table>_<column>_fkey` a second time and collide with that
    /// existing constraint — an unappliable migration. A **newly-added** FK column
    /// (an [`SchemaChange::AddColumn`], which renders its `REFERENCES` inline) is
    /// safe and is never flagged; only a pre-existing column gaining an FK is.
    AddForeignKeyToExistingColumn {
        /// The owning table name.
        table: String,
        /// The pre-existing column that gained an explicit foreign key.
        column: String,
    },

    /// A brand-new managed table whose model has one or more fields the parser
    /// could not represent (a generated enum, a bare `pub user: User` association)
    /// and therefore recorded a [`SchemaDiagnostic`](crate::schema::parse::SchemaDiagnostic)
    /// for instead of a column. A non-emittable marker: [`guard_plan`] refuses any
    /// plan containing it (with **no override**).
    ///
    /// It exists because emitting `CREATE TABLE` from the partial parser output
    /// would produce DDL that OMITS the skipped column(s) — the generated model
    /// still queries them, so the app would hit "column does not exist" at runtime
    /// the moment it touches the new table. A table missing a column the app
    /// queries is as broken as unappliable SQL, so the conservative stance refuses
    /// and directs the user to a manual migration rather than emit incomplete DDL.
    /// This fires ONLY for a table being CREATED; an existing table with a skipped
    /// column is handled by the `DropColumn`/`DropIndex` suppressions instead.
    CreateTableBlockedBySkippedField {
        /// The table that cannot be safely created.
        table: String,
        /// The parser-skipped field name(s) that would be missing from the DDL.
        fields: Vec<String>,
    },
}

/// Put the schema into the table name of each change, so the emitter writes
/// `schema.table`. A schema the engine cannot apply becomes a refusal marker.
fn apply_table_schemas(
    baseline: &[Table],
    desired: &ParsedSchema,
    backend: Backend,
    changes: &mut Vec<SchemaChange>,
) {
    let mut schemas: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    let mut conflicts: Vec<(String, String)> = Vec::new();
    for t in desired.tables.iter().chain(baseline) {
        if let Some(s) = t.schema.as_deref()
            && !autumn_schema_core::is_valid_schema_name(s)
        {
            conflicts.push((
                t.name.clone(),
                format!("`{s}` is not a plain lower-case schema name"),
            ));
        }
    }
    for (side, tables) in [
        ("desired", desired.tables.iter().collect::<Vec<_>>()),
        ("baseline", baseline.iter().collect::<Vec<_>>()),
    ] {
        for t in tables {
            match schemas.get(t.name.as_str()) {
                None => {
                    schemas.insert(t.name.as_str(), named_schema(t));
                }
                Some(seen) if *seen != named_schema(t) => conflicts.push((
                    t.name.clone(),
                    if side == "desired" {
                        "the name is used in two schemas; a table name can be in only one schema"
                            .to_owned()
                    } else {
                        let from = named_schema(t).unwrap_or("the default schema");
                        let to = seen.unwrap_or("the default schema");
                        format!(
                            "the table is in {from} but the model says {to}; \
                             moving a table to another schema is not generated. \
                             Write `ALTER TABLE ... SET SCHEMA` by hand"
                        )
                    },
                )),
                Some(_) => {}
            }
        }
    }
    if backend == Backend::Sqlite
        && let Some(t) = desired.tables.iter().find(|t| t.schema.is_some())
    {
        conflicts.push((t.name.clone(), "SQLite has no schemas".to_owned()));
    }
    conflicts.sort();
    conflicts.dedup();
    if !conflicts.is_empty() {
        changes.extend(
            conflicts
                .into_iter()
                .map(|(table, reason)| SchemaChange::TableSchemaConflict { table, reason }),
        );
        return;
    }
    let qualify = |table: &mut String| {
        if let Some(Some(schema)) = schemas.get(table.as_str()) {
            *table = format!("{schema}.{table}");
        }
    };
    // `REFERENCES x` finds `x` by the `search_path`, so name the schema.
    let qualify_fks = |columns: &mut [Column]| {
        for fk in columns.iter_mut().filter_map(|c| c.references.as_mut()) {
            qualify(&mut fk.table);
        }
    };
    for change in changes.iter_mut() {
        match change {
            SchemaChange::CreateTable(t) | SchemaChange::DropTable(t) => {
                qualify_fks(&mut t.columns);
            }
            SchemaChange::DropColumn { table, column }
            | SchemaChange::AddColumn { table, column } => {
                qualify_fks(std::slice::from_mut(column));
                qualify(table);
            }
            SchemaChange::RenameTable { from, to } => {
                if let Some(Some(schema)) = schemas.get(to.as_str()) {
                    *from = format!("{schema}.{from}");
                }
            }
            SchemaChange::RenameColumn { table, .. }
            | SchemaChange::RenameIndex { table, .. }
            | SchemaChange::AlterColumnType { table, .. }
            | SchemaChange::SetNotNull { table, .. }
            | SchemaChange::DropNotNull { table, .. }
            | SchemaChange::SetDefault { table, .. }
            | SchemaChange::AddIndex { table, .. }
            | SchemaChange::DropIndex { table, .. }
            | SchemaChange::AddCheck { table, .. } => qualify(table),
            SchemaChange::AddForeignKey {
                table, foreign_key, ..
            } => {
                qualify(table);
                qualify(&mut foreign_key.table);
            }
            _ => {}
        }
    }
}

/// Diff policy knobs.
#[derive(Debug, Clone, Copy, Default)]
pub struct DiffOptions {
    /// Second-tier destructive escape hatch. When `false` (the default), a plan
    /// containing a `DropColumn`/`DropTable` — or an ambiguous rename — is refused
    /// by [`guard_plan`]. When `true`, both are permitted (the rename is treated
    /// as an independent drop+add).
    pub allow_destructive: bool,

    /// Whether the DESIRED side can authoritatively express expression/partial
    /// indexes (an [`Index`] carrying a raw `definition`).
    ///
    /// `false` (the **default**) is the *model diff* case (`schema diff` /
    /// `--write-migration`, and doctor's model-vs-snapshot `compute_drift`): the
    /// desired side is parsed from the model DSL, which can only ever produce a
    /// plain `Index { definition: None, .. }` — it *cannot* express an
    /// expression/partial index. A baseline index carrying a `definition` is
    /// therefore an unmodellable/adopted construct, and [`diff_indexes`] **retains**
    /// it (never `DropIndex`/replace) — exactly like an unmanaged/adopted table.
    /// This retention is independent of `allow_destructive`: the declarative tool
    /// never drops what it cannot express.
    ///
    /// `true` is the *introspection diff* case (doctor's
    /// `database-schema-drift` `compute_db_schema_drift`, and `pull --dry-run`),
    /// where BOTH sides are complete introspections, so a `definition` index IS
    /// authoritative — a dropped/changed expression index is real drift and is
    /// still reported (via [`indexes_equivalent`]).
    ///
    /// [`diff_indexes`]: self::compute::diff_indexes
    /// [`indexes_equivalent`]: self::compute::indexes_equivalent
    pub definitions_authoritative: bool,
}

/// Why a computed plan is refused for emission (policy, not structure).
#[derive(Debug, thiserror::Error)]
pub enum DiffError {
    /// The plan drops a table or column and `--allow-destructive` was not passed.
    #[error(
        "refusing to emit a destructive migration: {summary}. \
         Re-run with --allow-destructive to generate it anyway."
    )]
    Destructive {
        /// A human-readable list of the destructive ops.
        summary: String,
        /// The destructive ops, for programmatic inspection.
        ops: Vec<DestructiveOp>,
    },

    /// A `#[renamed_from]` hint cannot apply (no override).
    #[error("cannot apply #[renamed_from] on table `{table}`: {reason}")]
    RenameConflict {
        /// The table the hint is on.
        table: String,
        /// Why the hint cannot apply.
        reason: String,
    },

    /// A table schema cannot apply (no override).
    #[error("cannot apply the schema of table `{table}`: {reason}")]
    TableSchema {
        /// The table.
        table: String,
        /// Why the schema cannot apply.
        reason: String,
    },

    /// A single table both dropped and added column(s) — possibly a rename.
    #[error(
        "ambiguous change on table `{table}`: column(s) [{}] disappeared and [{}] appeared. \
         If this is a rename, put #[renamed_from] on the new field \
         (for example #[renamed_from(\"old_name\")]); \
         refusing to emit a drop+add. Re-run with --allow-destructive to treat them \
         as independent drop/add.",
        .dropped.join(", "),
        .added.join(", ")
    )]
    PossibleRename {
        /// The table with the ambiguous change.
        table: String,
        /// The dropped column names.
        dropped: Vec<String>,
        /// The added column names.
        added: Vec<String>,
    },

    /// A both-present table's primary key changed (unsupported this slice, no
    /// override).
    #[error("primary-key change on table `{table}` is not supported in this slice")]
    PrimaryKeyChange {
        /// The table whose primary key changed.
        table: String,
    },

    /// An existing foreign key changed its target or its `ON DELETE` /
    /// `ON UPDATE` action. No flag overrides it. See
    /// [`SchemaChange::ForeignKeyChange`].
    #[error(
        "foreign-key change on `{table}.{column}` is not supported: the baseline has \
         `REFERENCES {from}`, the model has `REFERENCES {to}`. The engine cannot drop \
         the `{table}_{column}_fkey` constraint before it adds the new one. If the \
         database is correct, change the model to agree with it (for example \
         `#[references(on_delete = \"cascade\")]`). If the model is correct, write a \
         manual migration (`autumn generate migration`), apply it, then run \
         `autumn schema pull`."
    )]
    ForeignKeyChange {
        /// The owning table name.
        table: String,
        /// The column whose FK target changed.
        column: String,
        /// The baseline key.
        from: String,
        /// The desired key.
        to: String,
    },

    /// A column's `GENERATED … AS IDENTITY` clause changed between two authoritative
    /// introspections (unsupported this slice, **no override** — see
    /// [`SchemaChange::IdentityChange`]).
    #[error(
        "identity-generation change on `{table}.{column}` is not supported in this slice: \
         changing or dropping a `GENERATED … AS IDENTITY` clause requires an \
         `ADD`/`DROP`/`SET GENERATED` migration this engine does not auto-emit."
    )]
    IdentityChange {
        /// The owning table name.
        table: String,
        /// The column whose identity clause changed.
        column: String,
    },

    /// A table is dropped while another table (a retained baseline table, or a
    /// new/retained desired table) references it (unsupported this slice, **no
    /// override** — `--allow-destructive` does not permit it).
    #[error(
        "cannot drop table `{table}`: `{referencing_table}.{referencing_column}` \
         has a foreign key referencing it. Dropping `{table}` would violate that constraint, \
         and this engine has no way to drop the inbound foreign key first. Drop or retarget \
         `{referencing_table}.{referencing_column}` first. (--allow-destructive does not override \
         this: it authorizes losing this table's data, not breaking another table's integrity.)"
    )]
    DropTableInboundReference {
        /// The table that cannot be dropped.
        table: String,
        /// The table holding the inbound foreign key.
        referencing_table: String,
        /// The column carrying the inbound foreign key.
        referencing_column: String,
    },

    /// A column type change PG cannot cast implicitly (needs a manual `USING`
    /// clause), so a bare `ALTER COLUMN ... TYPE` would be rejected (unsupported
    /// this slice, **no override** — the SQL is unappliable, not merely lossy).
    #[error(
        "non-implicit type conversion on `{table}.{column}` from {from} to {to} requires a manual \
         migration with a USING clause — not supported in this slice"
    )]
    NonImplicitTypeConversion {
        /// The owning table name.
        table: String,
        /// The column name.
        column: String,
        /// The baseline SQL type.
        from: String,
        /// The desired SQL type.
        to: String,
    },

    /// An `ADD COLUMN` of a `NOT NULL` column without a default, to an existing
    /// table (unsupported this slice, **no override** — the SQL is unappliable on
    /// a table that already has rows, not merely lossy). Postgres validates the
    /// `NOT NULL` against existing rows the moment the column is added, so
    /// `ALTER TABLE t ADD COLUMN c <type> NOT NULL` fails on any non-empty table;
    /// the offline diff engine has no backfill value to synthesize. A brand-new
    /// [`SchemaChange::CreateTable`] carrying such a column is fine (the table is
    /// empty) and is **not** refused.
    #[error(
        "cannot add required column `{table}.{column}`: a NOT NULL column without a default \
         fails on a table that already has rows. Add a default (`#[default(...)]`) or make the \
         column nullable (`Option<...>`)."
    )]
    RequiredColumnWithoutDefault {
        /// The table gaining the column.
        table: String,
        /// The required column name.
        column: String,
    },

    /// A `SET NOT NULL` on an existing (previously-nullable) column (unsupported
    /// this slice, **no override** — the SQL is unappliable on a table whose
    /// column already holds NULLs, not merely lossy). Postgres validates the
    /// constraint against every existing row the instant `ALTER COLUMN ... SET
    /// NOT NULL` runs, so it fails on any pre-existing NULL; the offline diff
    /// engine has no backfill value to synthesize. This is the exact sibling of
    /// [`DiffError::RequiredColumnWithoutDefault`] (adding a required column) —
    /// the only appliable form would be a simultaneous default plus a backfill,
    /// which is not expressible offline, so the engine refuses rather than emit
    /// an unappliable migration. The inverse [`SchemaChange::DropNotNull`]
    /// (non-null → nullable) is always safe and is never refused.
    #[error(
        "cannot set `{table}.{column}` NOT NULL: existing NULL rows would fail the constraint. \
         Backfill the column and apply the change manually, or keep it nullable (`Option<...>`)."
    )]
    SetNotNullRequiresBackfill {
        /// The owning table.
        table: String,
        /// The column being made non-null.
        column: String,
    },

    /// A unique-index add whose columns ALL pre-existed on an existing table
    /// (unsupported this slice, **no override** — the SQL is unappliable on a
    /// table whose existing rows may already hold duplicate values, not merely
    /// lossy). Postgres validates uniqueness against every existing row the
    /// instant `CREATE UNIQUE INDEX` runs, so it fails on any pre-existing
    /// duplicate; the offline diff engine cannot dedup the data. This is the
    /// index-level sibling of [`DiffError::SetNotNullRequiresBackfill`]. It fires
    /// only for an [`SchemaChange::AddIndex`] with `unique: true` on a
    /// pre-existing table where **none** of the indexed columns is being added in
    /// the same plan — a unique index on a brand-new [`SchemaChange::CreateTable`]
    /// (empty table) or one touching a newly-added column (whose existing rows are
    /// all NULL, which Postgres treats as distinct) is always safe and is never
    /// refused. A non-unique `AddIndex` is likewise never refused.
    #[error(
        "cannot add unique index `{index}` on `{table}`: existing rows may contain duplicate \
         values that would fail `CREATE UNIQUE INDEX`. Resolve duplicates and apply this \
         manually, or drop the uniqueness requirement."
    )]
    UniqueIndexRequiresDedup {
        /// The owning table.
        table: String,
        /// The unique index being added.
        index: String,
    },

    /// A column type change on a column that participates in a foreign-key
    /// constraint (unsupported this slice, **no override** — the SQL is
    /// unappliable, not merely lossy). Postgres rejects `ALTER COLUMN ... TYPE` on
    /// a column bound by an FK constraint (as either the referencing column or the
    /// referenced key), and this engine has no `DropForeignKey`/re-add path to
    /// clear the constraint first. This applies even to the implicit widenings the
    /// [`DiffError::NonImplicitTypeConversion`] guard would otherwise allow.
    #[error(
        "cannot change the type of `{table}.{column}`: it participates in a foreign-key \
         constraint, which this engine cannot drop and recreate. Change the type via a manual \
         migration that drops and recreates the foreign key."
    )]
    TypeChangeOnForeignKeyColumn {
        /// The owning table name.
        table: String,
        /// The column whose type change is blocked by an FK constraint.
        column: String,
    },

    /// An explicit foreign key was added to a **pre-existing** column whose
    /// baseline recorded no foreign key (unsupported this slice, **no override** —
    /// the SQL may be unappliable, not merely lossy). Because the slice-2 parser
    /// cannot see a generated `#[belongs_to(...)]` association FK (a `<name>_id`
    /// column parses as a plain `Int64` with `references: None` and no diagnostic),
    /// a baseline `references: None` on a pre-existing column is *unknown*, not
    /// proof the database lacks a constraint: the column may already carry an
    /// inline `REFERENCES` named `<table>_<column>_fkey`, so a fresh
    /// `ADD CONSTRAINT` of that same name would collide. A brand-new FK column (an
    /// `ADD COLUMN` with an inline `REFERENCES`) is safe and is never refused.
    #[error(
        "cannot add a foreign key to the pre-existing column `{table}.{column}`: the offline \
         snapshot cannot confirm whether the database already has a constraint for it (e.g. a \
         generated association foreign key), and adding a duplicate `{table}_{column}_fkey` would \
         fail. Add the foreign key via a manual migration, or re-snapshot from an authoritative \
         source."
    )]
    AddForeignKeyToPreexistingColumn {
        /// The owning table name.
        table: String,
        /// The pre-existing column that gained an explicit foreign key.
        column: String,
    },

    /// A generated FK-constraint or index identifier is emitted more than once, or
    /// exceeds Postgres's 63-byte identifier limit, or collides with another
    /// generated name after PG truncates both to 63 bytes (unsupported this slice,
    /// **no override** — the SQL is unappliable, not merely lossy). Postgres
    /// silently truncates any identifier to `NAMEDATALEN - 1` (63) bytes, so an
    /// over-long generated name is both renamed on apply (risking a mismatch with
    /// hand-written SQL) and a duplicate-relation hazard when two names share their
    /// first 63 bytes. A second, distinct hazard: two generated names that are
    /// *exactly* identical (e.g. a `#[unique] foo` field and a separate field named
    /// `foo_unique` both yield `idx_<table>_foo_unique`) — PG accepts the first
    /// `CREATE INDEX`/`ADD CONSTRAINT` and rejects the second as a duplicate
    /// relation. Postgres-only: `SQLite` has no comparable short limit.
    #[error(
        "generated constraint/index name `{name}` is emitted more than once, or exceeds \
         PostgreSQL's 63-byte identifier limit (colliding with another generated name after \
         truncation to 63 bytes); rename the offending field or shorten the table/column names."
    )]
    GeneratedIdentifierTooLong {
        /// The offending generated identifier.
        name: String,
    },

    /// A brand-new managed table whose model has field(s) the schema parser could
    /// not represent (a generated enum, a bare association like `pub user: User`),
    /// so the parser recorded a diagnostic and skipped the column(s) (unsupported
    /// this slice, **no override** — the DDL would be incomplete, not merely lossy).
    /// Emitting `CREATE TABLE` from that partial output would omit the skipped
    /// column(s), but the generated model still queries them, so the app would fail
    /// with "column does not exist" at runtime. A table missing a queried column is
    /// as broken as unappliable SQL, so the engine refuses rather than emit
    /// incomplete DDL. This applies only to a table being CREATED — an existing
    /// table with a skipped column keeps that column via the drop suppressions.
    #[error(
        "cannot generate `CREATE TABLE {table}`: the model has field(s) the schema parser \
         could not represent ({}), so the generated DDL would omit those column(s) and the \
         application would query a missing column at runtime. Write this table's migration \
         manually.",
        .fields.join(", ")
    )]
    CreateTableWithSkippedField {
        /// The table that cannot be safely created.
        table: String,
        /// The parser-skipped field name(s) that would be missing from the DDL.
        fields: Vec<String>,
    },
}

/// A single destructive operation, for [`DiffError::Destructive`] inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestructiveOp {
    /// `DROP TABLE <name>`.
    Table(String),
    /// `DROP COLUMN <table>.<column>`.
    Column {
        /// The owning table.
        table: String,
        /// The dropped column.
        column: String,
    },
}

/// Why a plan cannot be rendered to SQL on its backend.
#[derive(Debug, thiserror::Error)]
pub enum EmitError {
    /// A change kind that this slice cannot render on `backend` (slice 5 owns the
    /// full `SQLite` `ALTER` path).
    #[error("change kind `{kind}` is not renderable on {backend:?} yet (slice 5 owns full SQLite)")]
    UnsupportedOnBackend {
        /// The unrenderable change kind.
        kind: &'static str,
        /// The backend it could not be rendered on.
        backend: Backend,
    },

    /// Two or more newly-created tables reference each other through inline
    /// foreign keys, so no `CREATE TABLE` order satisfies all of them. Inline
    /// `REFERENCES` cannot express a cycle (it needs a deferred `ALTER TABLE ADD
    /// CONSTRAINT` after all the `CREATE`s, deferred to a later slice), so this
    /// slice refuses rather than emitting a migration that cannot apply.
    #[error(
        "cannot order the new tables for creation: a foreign-key dependency cycle exists among \
         [{}]. Inline-FK cycles are not supported in this slice.",
        .tables.join(", ")
    )]
    CyclicTableDependencies {
        /// The tables participating in the cycle (sorted, for a stable message).
        tables: Vec<String>,
    },

    /// A `SQLite` `ALTER`-family change needs the table-recreate strategy, but the
    /// full table shape required to rebuild it is unavailable (the context-free
    /// [`emit_up_sql`] / [`emit_down_sql`] were used, or the shape is missing from
    /// the [`SchemaContext`]). Use [`emit_up_sql_with_context`] /
    /// [`emit_down_sql_with_context`] with a populated context.
    ///
    /// [`emit_up_sql`]: self::emit::emit_up_sql
    /// [`emit_down_sql`]: self::emit::emit_down_sql
    #[error("cannot rebuild SQLite table `{table}` for change `{kind}`: {reason}")]
    SqliteRebuildUnsupported {
        /// The table that could not be rebuilt.
        table: String,
        /// The kind of rebuild that was attempted.
        kind: &'static str,
        /// Why the rebuild could not be rendered.
        reason: String,
    },
}

// ---------------------------------------------------------------------------
// Structural diff
// ---------------------------------------------------------------------------

/// A human-readable plan summary for the default (no `--write-migration`) output.
#[must_use]
pub fn describe_plan(plan: &MigrationPlan) -> String {
    let backend = match plan.backend {
        Backend::Postgres => "postgres",
        Backend::Sqlite => "sqlite",
    };
    let mut out = format!(
        "Migration plan ({backend}): {} change(s)\n",
        plan.changes.len()
    );
    for change in &plan.changes {
        let _ = writeln!(out, "  {}", describe_change(change));
    }
    out
}

/// A one-line description of a single change.
fn describe_change(change: &SchemaChange) -> String {
    match change {
        SchemaChange::RenameTable { from, to } => format!("~ RENAME TABLE {from} TO {to}"),
        SchemaChange::RenameColumn { table, from, to } => {
            format!("~ RENAME COLUMN {table}.{from} TO {to}")
        }
        SchemaChange::RenameIndex { table, from, index } => {
            format!("~ RENAME INDEX {from} TO {} ON {table}", index.name)
        }
        SchemaChange::RenameConflict { table, reason } => {
            format!("! RENAME on {table}: {reason} (refused)")
        }
        SchemaChange::TableSchemaConflict { table, reason } => {
            format!("! SCHEMA of {table}: {reason} (refused)")
        }
        SchemaChange::CreateTable(t) => format!("+ CREATE TABLE {}", t.qualified_name()),
        SchemaChange::DropTable(t) => format!("- DROP TABLE {}", t.qualified_name()),
        SchemaChange::AddColumn { table, column } => {
            format!("+ ADD COLUMN {table}.{}", column.name)
        }
        SchemaChange::DropColumn { table, column } => {
            format!("- DROP COLUMN {table}.{}", column.name)
        }
        SchemaChange::AlterColumnType {
            table,
            column,
            from,
            to,
        } => format!(
            "~ ALTER COLUMN {table}.{column} TYPE {} (was {})",
            to.sql_type(Backend::Postgres),
            from.sql_type(Backend::Postgres)
        ),
        SchemaChange::SetNotNull { table, column } => {
            format!("~ SET NOT NULL {table}.{column}")
        }
        SchemaChange::DropNotNull { table, column } => {
            format!("~ DROP NOT NULL {table}.{column}")
        }
        SchemaChange::SetDefault { table, column, .. } => {
            format!("~ SET DEFAULT {table}.{column}")
        }
        SchemaChange::AddForeignKey { table, column, .. } => {
            format!("+ ADD FOREIGN KEY {table}.{column}")
        }
        SchemaChange::AddIndex { table, index } => {
            format!("+ ADD INDEX {} ON {table}", index.name)
        }
        SchemaChange::DropIndex { table, index } => {
            format!("- DROP INDEX {} ON {table}", index.name)
        }
        SchemaChange::AddCheck { table, check } => format!(
            "+ ADD CHECK {} ON {table}",
            check.name.as_deref().unwrap_or("(unnamed)")
        ),
        SchemaChange::PrimaryKeyChange { table } => {
            format!("! PRIMARY KEY CHANGE on {table} (refused)")
        }
        SchemaChange::ForeignKeyChange {
            table,
            column,
            from,
            to,
        } => {
            format!("! FOREIGN KEY CHANGE on {table}.{column}: {from} -> {to} (refused)")
        }
        SchemaChange::IdentityChange { table, column } => {
            format!("! IDENTITY CHANGE on {table}.{column} (refused)")
        }
        SchemaChange::DropTableBlockedByInboundFk {
            table,
            referencing_table,
            referencing_column,
        } => format!(
            "! DROP TABLE {table} blocked by retained FK {referencing_table}.{referencing_column} (refused)"
        ),
        SchemaChange::AlterColumnTypeBlockedByFk { table, column } => {
            format!(
                "! ALTER COLUMN {table}.{column} TYPE blocked by foreign-key constraint (refused)"
            )
        }
        SchemaChange::AddForeignKeyToExistingColumn { table, column } => {
            format!("! ADD FOREIGN KEY on pre-existing column {table}.{column} (refused)")
        }
        SchemaChange::CreateTableBlockedBySkippedField { table, fields } => {
            format!(
                "! CREATE TABLE {table} blocked by parser-skipped field(s) [{}] (refused)",
                fields.join(", ")
            )
        }
    }
}

#[cfg(test)]
#[allow(clippy::needless_raw_string_hashes)]
mod tests;
