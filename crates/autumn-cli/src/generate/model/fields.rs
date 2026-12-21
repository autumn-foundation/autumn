//! Field lookups, `lock_version` and `--unique`.

use super::super::GenerateError;
use super::super::dsl::{Field, FieldKind};

use super::attrs::validate_known_field;

pub(super) fn split_key_value(token: &str, sep: char) -> Result<(&str, &str), GenerateError> {
    let (key, value) = token
        .split_once(sep)
        .ok_or_else(|| GenerateError::InvalidField {
            token: token.to_owned(),
            reason: format!("expected `field{sep}value`"),
        })?;
    let key = key.trim();
    let value = value.trim();
    if key.is_empty() || value.is_empty() {
        return Err(GenerateError::InvalidField {
            token: token.to_owned(),
            reason: format!("expected non-empty field and value in `field{sep}value`"),
        });
    }
    Ok((key, value))
}

pub fn field_by_name<'a>(fields: &'a [Field], name: &str) -> Option<&'a Field> {
    fields.iter().find(|field| field.name == name)
}

/// The column name a model declares to opt into optimistic concurrency
/// (issue #1318).
///
/// The framework's optimistic-locking primitive (issue #575) keys off the
/// `#[lock_version]` field attribute, not off a name — but the *generators*
/// need a nameless-DSL way to opt in, and `lock_version` is the name Rails,
/// Ecto, and this framework's own docs (`docs/guide/cloud-native.md`) already
/// use. Declaring `lock_version:i32` in a `generate model`/`generate scaffold`
/// field list is therefore the opt-in: the generator wires the attribute, the
/// SQL default, and (for scaffolds) the conflict-aware edit form.
pub const LOCK_VERSION_COLUMN: &str = "lock_version";

/// The model's optimistic-locking column, if it declares one (issue #1318).
///
/// Callers can assume the returned field passed [`validate_lock_version_field`]
/// — every planning entry point runs that check before rendering.
#[must_use]
pub fn lock_version_field(fields: &[Field]) -> Option<&Field> {
    field_by_name(fields, LOCK_VERSION_COLUMN)
}

/// Whether `field` is a usable optimistic-locking column (issue #1318): named
/// `lock_version`, non-nullable, and an integer counter.
///
/// The stricter test than [`lock_version_field`], for the call sites that must
/// decide what SQL/attribute to emit rather than whether to complain. A field
/// named `lock_version` that fails this predicate is rejected by
/// [`validate_lock_version_field`] on every planning path, so the two agree —
/// but the emission sites stay independently safe if a future entry point
/// forgets the check.
#[must_use]
pub fn is_lock_version_column(field: &Field) -> bool {
    field.name == LOCK_VERSION_COLUMN
        && !field.nullable
        && matches!(field.kind, FieldKind::I32 | FieldKind::I64)
}

/// Reject a `lock_version` column the locking primitive can't actually use.
///
/// `#[lock_version]`'s generated comparison reads the column as an `i64`, so a
/// non-integer or nullable column would either fail to compile in the emitted
/// model or silently never conflict-check. Failing here — before any file is
/// written — beats handing the author a scaffold that *looks* concurrency-safe
/// and isn't.
///
/// # Errors
/// Returns [`GenerateError::InvalidField`] when a field named `lock_version`
/// is not a non-nullable `i32`/`i64`.
pub fn validate_lock_version_field(
    fields: &[Field],
    defaults: &[String],
) -> Result<(), GenerateError> {
    let Some(field) = lock_version_field(fields) else {
        return Ok(());
    };
    if !is_lock_version_column(field) {
        return Err(GenerateError::InvalidField {
            token: format!("{}:{}", field.name, field.rust_type()),
            reason: format!(
                "the `{LOCK_VERSION_COLUMN}` column opts the model into optimistic locking \
                 (issue #575), so it must be a non-nullable `i32` or `i64` counter — the \
                 generated comparison reads it as an integer. Declare it as \
                 `{LOCK_VERSION_COLUMN}:i32` (or `{LOCK_VERSION_COLUMN}:i64`), or rename the \
                 column if it was not meant to be a lock version."
            ),
        });
    }
    // The `unique` + `--default` check in `parse_model_metadata_for` runs before the lock
    // column's default is injected, so it never sees this pairing.
    if field.unique {
        return Err(GenerateError::InvalidField {
            token: format!("{}:unique", field.name),
            reason: format!(
                "`{LOCK_VERSION_COLUMN}` cannot be `unique`: it is managed by the database \
                 and defaults to 0 on every insert, so a unique index on it would reject the \
                 second row ever created. Drop the `unique` marker."
            ),
        });
    }
    // The generated UPDATE computes `lock_version + 1` in SQL, and Postgres raises `integer out
    // of range` instead of wrapping, so a seed at the type's maximum fails the first update.
    // See the scaffold's `lock_bump` for why the SQL does not emulate `wrapping_add`.
    let ceiling = if field.kind == FieldKind::I64 {
        i64::MAX
    } else {
        i64::from(i32::MAX)
    };
    for default in defaults {
        let Some((name, value)) = default.split_once('=') else {
            continue;
        };
        if name.trim() != LOCK_VERSION_COLUMN {
            continue;
        }
        if value.trim().parse::<i64>() == Ok(ceiling) {
            return Err(GenerateError::InvalidField {
                token: default.clone(),
                reason: format!(
                    "`{LOCK_VERSION_COLUMN}` cannot be seeded at {ceiling}, the largest value \
                     `{ty}` can hold: the generated UPDATE increments the column in SQL, so the \
                     first save on every row would fail with `integer out of range`. Seed a \
                     lower value, or declare `{LOCK_VERSION_COLUMN}:i64` for more headroom.",
                    ty = field.rust_type(),
                ),
            });
        }
    }
    Ok(())
}

/// Apply `--unique FIELD` flags (issue #1032) to already-parsed fields,
/// mirroring `--index`'s validate-then-apply shape. Unlike `--index`
/// (tracked externally in `ModelMetadata.indexes`), `unique` is carried on
/// the field itself ([`Field::unique`]) — the DSL's inline `:unique`
/// modifier and this flag converge on the same bit, so every SQL-emission
/// and repository-derive call site only ever needs to check `field.unique`.
///
/// # Errors
/// Returns [`GenerateError::InvalidField`] for an unknown field name.
pub fn apply_unique_flags(fields: &mut [Field], uniques: &[String]) -> Result<(), GenerateError> {
    for unique in uniques {
        let field_name = unique.trim();
        validate_known_field(fields, field_name, unique)?;
        if let Some(field) = fields.iter_mut().find(|f| f.name == field_name) {
            field.unique = true;
        }
    }
    Ok(())
}
