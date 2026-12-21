//! Metadata parsing and field-option checks.

use super::super::GenerateError;
use super::super::dsl::{EncryptedMode, Field, IdType, randomized_equality_lookup_reason};
use autumn_web::config::DatabaseBackend;

use super::attrs::{
    is_string_like, render_validation_attr, sql_default_literal, validate_known_field,
};
use super::fields::{LOCK_VERSION_COLUMN, field_by_name, is_lock_version_column, split_key_value};
use super::options::{ModelMetadata, ModelOptions};

// Test-only Postgres wrapper. `parse_model_metadata_for` does not doc-link here: this
// item is `#[cfg(test)]`, so the link would break the doc build.
#[cfg(test)]
pub fn parse_model_metadata(
    fields: &[Field],
    options: &ModelOptions,
) -> Result<ModelMetadata, GenerateError> {
    parse_model_metadata_for(DatabaseBackend::Postgres, fields, options)
}

/// Fold every metadata-bearing `--flag` (`--index`, `--validate`, `--default`,
/// `--searchable`, …) into a [`ModelMetadata`], validated against `fields`.
///
/// `backend` reaches only `--default` rendering (issue #1924): a `decimal`
/// default is an unquoted numeric literal on Postgres and a quoted, normalized
/// text literal on `SQLite`. See [`sql_default_literal`].
///
/// # Errors
/// Returns [`GenerateError::InvalidField`] for a flag naming an unknown field,
/// or carrying a value the field's kind cannot take.
#[allow(
    clippy::too_many_lines,
    reason = "one validation pass per `--flag` that contributes model metadata; \
              splitting it would scatter the shared `metadata` accumulator"
)]
pub fn parse_model_metadata_for(
    backend: DatabaseBackend,
    fields: &[Field],
    options: &ModelOptions,
) -> Result<ModelMetadata, GenerateError> {
    let mut metadata = ModelMetadata::default();

    for index in &options.indexes {
        let field_name = index.trim();
        validate_known_field(fields, field_name, index)?;
        metadata.indexes.insert(field_name.to_owned());
    }

    for validation in &options.validations {
        let (field_name, rule) = split_key_value(validation, '=')?;
        let field =
            field_by_name(fields, field_name).ok_or_else(|| GenerateError::InvalidField {
                token: validation.clone(),
                reason: format!("unknown field '{field_name}'"),
            })?;
        let attr =
            render_validation_attr(field, rule).map_err(|reason| GenerateError::InvalidField {
                token: validation.clone(),
                reason,
            })?;
        metadata
            .validations
            .entry(field_name.to_owned())
            .or_default()
            .push(attr);
    }

    // DSL brace constraints (`title:String{min=3,max=120}`) feed the same `#[validate(...)]`
    // attrs as `--validate` (#1388), deduped so a rule declared both ways is emitted once.
    for field in fields {
        if field.constraints.is_empty() {
            continue;
        }
        for attr in field.validation_attrs() {
            let entry = metadata.validations.entry(field.name.clone()).or_default();
            if !entry.contains(&attr) {
                entry.push(attr);
            }
        }
    }

    for default in &options.defaults {
        let (field_name, value) = split_key_value(default, '=')?;
        let field =
            field_by_name(fields, field_name).ok_or_else(|| GenerateError::InvalidField {
                token: default.clone(),
                reason: format!("unknown field '{field_name}'"),
            })?;
        if field.unique {
            return Err(GenerateError::InvalidField {
                token: default.clone(),
                reason: format!(
                    "field '{field_name}' cannot be both `unique` and have a `--default` \
                     value — a defaulted unique column either only supports one row ever \
                     (a constant default collides with itself on every later insert) or \
                     has no form control to show a duplicate-value error against (the \
                     generated form omits defaulted fields). Remove one of the two."
                ),
            });
        }
        let sql = sql_default_literal(field, value, backend).map_err(|reason| {
            GenerateError::InvalidField {
                token: default.clone(),
                reason,
            }
        })?;
        metadata.defaults.insert(field_name.to_owned(), sql);
    }

    // A `lock_version` column (#1318) is excluded from `New{Model}`, so the SQL column needs a
    // `DEFAULT` or every insert fails NOT NULL. Recording it as a default also drops it from
    // the scaffold form. An explicit `--default lock_version=<n>` wins.
    // Not validated here: this also runs when planning a `destroy`, so the generation entry
    // points call `validate_lock_version_field` themselves.
    if fields.iter().any(is_lock_version_column) {
        metadata
            .defaults
            .entry(LOCK_VERSION_COLUMN.to_owned())
            .or_insert_with(|| "0".to_owned());
    }

    // `position` (#1358) and `commentable` counter (#1367) columns are DB-managed too and need
    // `DEFAULT 0`. For `position` it is a placeholder the repository's insert hook overwrites
    // in the same transaction. For a counter, `NOT NULL DEFAULT 0` is load-bearing: the
    // maintenance is `SET c = c + 1`, and `NULL + 1` is `NULL`.
    for f in fields {
        if f.kind.is_server_managed() {
            metadata
                .defaults
                .entry(f.name.clone())
                .or_insert_with(|| "0".to_owned());
        }
    }

    // The repository macro's `search_page` hardcodes an `i64` primary key, so `--searchable`
    // with any other id type would not compile.
    if !options.searchable.is_empty() && options.id_type != IdType::BigSerial {
        return Err(GenerateError::Config(format!(
            "`--searchable` requires an i64 (bigint) primary key; full-text search does not \
             yet support `{}` ids (the repository's `search_page` is hardcoded to `i64`). \
             Re-run without `--searchable`, or use the default `--id bigint` primary key.",
            options.id_type.rust_type()
        )));
    }

    // The FTS migration adds a `search_vector` column, so a model field of that name fails
    // `autumn migrate` with a duplicate column. Matched case-insensitively.
    if !options.searchable.is_empty()
        && let Some(field) = fields
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case("search_vector"))
    {
        return Err(GenerateError::Config(format!(
            "`{}` is a reserved column name for `--searchable` models: `search_vector` is \
             the generated tsvector column the FTS migration adds, so a model field of the \
             same name collides with it (duplicate column at `autumn migrate`). Rename the \
             field, or drop `--searchable`.",
            field.name
        )));
    }

    // Only `String`/`Text` fields can feed a `tsvector` (#1319). Weights follow field order:
    // the first gets `A`, the rest `B`/`C`/`D` (capped at `D`).
    for (i, name) in options.searchable.iter().enumerate() {
        let field_name = name.trim();
        let field = field_by_name(fields, field_name).ok_or_else(|| {
            GenerateError::Config(format!(
                "--searchable names '{field_name}', which is not a field of this model. \
                 Only declared text fields can be full-text searchable."
            ))
        })?;
        if !is_string_like(field) {
            return Err(GenerateError::Config(format!(
                "--searchable field '{field_name}' is `{}`, but only text fields \
                 (`String`/`Text`) can be full-text searchable. Remove it from \
                 --searchable (numbers, bools, dates, and references are not text).",
                field.rust_type()
            )));
        }
        // The `--searchable` + `{encrypted}` refusal lives in `validate_encrypted_fields`: this
        // function also runs when planning a `destroy`, which must not be refused.
        let weight = b"ABCD"[i.min(3)] as char;
        metadata.searchable.push((field_name.to_owned(), weight));
    }
    if !metadata.searchable.is_empty() {
        // The FTS dictionary is not configurable yet; `english` is the common default.
        metadata.search_language = Some("english".to_owned());
    }

    Ok(metadata)
}

/// Reject every `{translatable}` combination the `#[model]` macro refuses,
/// expressed through a *flag* rather than a `{…}` modifier (issue #1384).
///
/// `parse_field` already rejects the modifier spellings (`:unique`, a nullable
/// column, `{encrypted}`, `:states(…)`, the `#[validate]` fan-out). The flags
/// below are folded in **after** parsing — `--unique` by `apply_unique_flags`,
/// the others straight from `options` — so without this pass they slip through
/// and produce either a UNIQUE index over a JSON container (silently useless)
/// or a generated project that does not compile.
///
/// Generation-only: `autumn destroy` recomputes the same plan and must not be
/// blocked by a refusal that only makes sense when emitting.
///
/// # Errors
/// Returns [`GenerateError::Config`] naming the field, the offending flag, and
/// why the combination cannot work.
pub fn validate_translatable_fields(
    fields: &[Field],
    options: &ModelOptions,
) -> Result<(), GenerateError> {
    for field in fields.iter().filter(|f| f.is_translatable()) {
        let name = &field.name;
        if field.unique {
            return Err(GenerateError::Config(format!(
                "field '{name}' is `{{translatable}}` and cannot be `--unique`: the index would                  compare whole per-locale containers, so identical text translated into                  different locale sets would never collide, and the derived `find_by_{name}`                  lookup could never match. Put the uniqueness on a non-translatable column                  (e.g. a `slug`)."
            )));
        }
        if options.indexes.iter().any(|i| i.trim() == *name) {
            return Err(GenerateError::Config(format!(
                "field '{name}' is `{{translatable}}` and cannot be `--index`ed: an equality                  index over a JSON container matches whole containers, never a single locale's                  value (the `#[model]` macro refuses `#[indexed]` + `#[translatable]` for the                  same reason). Drop it from `--index`."
            )));
        }
        if options.searchable.iter().any(|s| s.trim() == *name) {
            return Err(GenerateError::Config(format!(
                "field '{name}' is `{{translatable}}` and cannot be `--searchable`: full-text                  search indexes the stored column, which is a JSON container — the index would                  match locale tags and JSON punctuation, not the prose (the `#[model]` macro                  refuses `#[searchable]` + `#[translatable]`). Drop it from `--searchable`, or                  keep a separate non-translatable column to search."
            )));
        }
        if options.shard_key.as_deref().map(str::trim) == Some(name.as_str()) {
            return Err(GenerateError::Config(format!(
                "field '{name}' is `{{translatable}}` and cannot be the `--shard-key`: the                  shard is chosen by hashing the column value, and a container whose bytes                  change every time any locale is edited would move the row between shards.                  Shard on a stable column (e.g. `tenant_id`)."
            )));
        }
    }
    Ok(())
}

/// Reject every `{encrypted}` combination the encryption runtime or the
/// `#[model]` macro cannot honour (issue #1340), after `--unique` flags have
/// been folded into the fields so both spellings of "make this column
/// equality-queryable" are covered by one check.
///
/// The DSL parser already refuses the per-token combinations it can see
/// (non-`String` kinds, `Option<…>`, `:unique`, `:states(…)`). What is left are
/// the *flag* spellings, which only exist once the caller's options are known.
///
/// Generation-only, like [`validate_lock_version_field`]: `autumn destroy`
/// recomputes the plan it is about to revert, and refusing there would strand
/// the very files the user asked to delete — before `Plan::revert` ever sees
/// `--force`. Nothing these rules reject can be generated in the first place
/// today, but the destroy path must not depend on that staying true.
///
/// # Errors
/// [`GenerateError::InvalidField`] naming the offending field and the fix.
///
/// [`validate_lock_version_field`]: super::fields::validate_lock_version_field
pub fn validate_encrypted_fields(
    fields: &[Field],
    options: &ModelOptions,
) -> Result<(), GenerateError> {
    for field in fields {
        if !field.is_encrypted() {
            continue;
        }
        // `--unique` gets the same refusal as the DSL's `:unique`.
        if field.is_randomized_encrypted() && field.unique {
            return Err(GenerateError::InvalidField {
                token: field.name.clone(),
                reason: randomized_equality_lookup_reason(&field.name, "is `unique`"),
            });
        }
        // An index over randomized ciphertext never serves a lookup: every write encrypts the same
        // plaintext differently. On a deterministic column the index is useful, so it is allowed.
        if field.is_randomized_encrypted() && options.indexes.iter().any(|i| i.trim() == field.name)
        {
            return Err(GenerateError::InvalidField {
                token: field.name.clone(),
                reason: randomized_equality_lookup_reason(&field.name, "has an `--index`"),
            });
        }
        if options.shard_key.as_deref().map(str::trim) == Some(field.name.as_str()) {
            return Err(GenerateError::InvalidField {
                token: field.name.clone(),
                reason: format!(
                    "field '{}' is `{{encrypted}}` and cannot be the `--shard-key`: the shard is \
                     chosen by hashing the column value, which is ciphertext on disk — a \
                     randomized column hashes differently on every write, and a deterministic \
                     one would leak plaintext equality through shard placement. Shard on a \
                     non-encrypted column (e.g. `tenant_id`).",
                    field.name
                ),
            });
        }
        if options.searchable.iter().any(|s| s.trim() == field.name) {
            return Err(GenerateError::InvalidField {
                token: field.name.clone(),
                reason: format!(
                    "field '{}' is `{{encrypted}}` and cannot be `--searchable`: full-text \
                     search indexes the stored column, which holds ciphertext, so plaintext \
                     searches would never match (the `#[model]` macro refuses `#[searchable]` \
                     + `#[encrypted]`). Drop it from `--searchable`, or keep a separate \
                     non-encrypted column to search.",
                    field.name
                ),
            });
        }
        if options
            .defaults
            .iter()
            .filter_map(|d| d.split_once('=').map(|(name, _)| name.trim()))
            .any(|name| name == field.name)
        {
            return Err(GenerateError::InvalidField {
                token: field.name.clone(),
                reason: format!(
                    "field '{}' is `{{encrypted}}` and cannot also have a `--default`: a \
                     defaulted column bypasses the insert path that encrypts the value, so the \
                     column would store unencrypted data the decrypting reader then rejects \
                     (the `#[model]` macro refuses `#[default]` + `#[encrypted]`). Set the \
                     value explicitly on insert instead.",
                    field.name
                ),
            });
        }
    }
    Ok(())
}

/// The "you still need key material" next step for a model that declares at
/// least one `{encrypted}` column (issue #1340), or `None` when it declares
/// none.
///
/// The generated app boots either way — a missing key ring is a warning in
/// dev/test and a hard failure only in production (see
/// `autumn_web::app`'s `fail_fast_on_missing_encryption_keys`) — but every read
/// and write of the new column fails until the credentials exist. Naming the
/// command and the exact credential paths here is the difference between a
/// working on-ramp and a confusing first request.
#[must_use]
pub fn encryption_key_material_warning(fields: &[Field]) -> Option<String> {
    if !fields.iter().any(Field::is_encrypted) {
        return None;
    }
    let deterministic = fields
        .iter()
        .any(|f| f.encrypted_mode() == Some(EncryptedMode::Deterministic));
    // One paragraph: `Plan::print_warnings` does no continuation-line indenting, so an embedded
    // TOML block would misalign. The dotted credential paths match the runtime's
    // misconfiguration diagnostic, so the two can be grepped against each other.
    let extra = if deterministic {
        " and `active_record_encryption.deterministic_key` (required by the \
         deterministic column(s) declared here)"
    } else {
        ""
    };
    Some(format!(
        "This model has at-rest encrypted column(s), which are inert until key material \
         exists: reads and writes of them fail in dev and the app refuses to boot in \
         production. Run `autumn credentials edit` and set \
         `active_record_encryption.primary_key`, \
         `active_record_encryption.key_derivation_salt`{extra} — each a fresh \
         `openssl rand -hex 32` (16 for the salt). \
         See docs/guide/attribute-encryption.md."
    ))
}
