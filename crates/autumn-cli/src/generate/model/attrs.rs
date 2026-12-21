//! Validation attributes and SQL default literals.

use super::super::GenerateError;
use super::super::dsl::{Field, FieldKind};
use autumn_web::config::DatabaseBackend;

use super::fields::field_by_name;

pub(super) fn validate_known_field(
    fields: &[Field],
    field_name: &str,
    token: &str,
) -> Result<(), GenerateError> {
    if field_by_name(fields, field_name).is_some() {
        Ok(())
    } else {
        Err(GenerateError::InvalidField {
            token: token.to_owned(),
            reason: format!("unknown field '{field_name}'"),
        })
    }
}

pub(super) fn render_validation_attr(field: &Field, rule: &str) -> Result<String, String> {
    if rule == "url" || rule == "email" {
        // `richtext` passes `is_string_like` for length rules, but a Markdown body never passes
        // a single-line format validator. Matches the DSL's refusal of `body:richtext{email}`
        // (#1255).
        if !is_string_like(field) || field.kind.is_rich_text() {
            return Err(format!("{rule} validation requires String or Text fields"));
        }
        return Ok(rule.to_owned());
    }

    let Some(rest) = rule.strip_prefix("length:") else {
        return Err("supported validation rules: url, email, length:min=N,max=N".to_owned());
    };
    if !is_string_like(field) {
        return Err("length validation requires String or Text fields".to_owned());
    }
    let mut min = None;
    let mut max = None;
    for part in rest.split(',') {
        let (key, value) = part
            .split_once('=')
            .ok_or_else(|| "length validation expects min=N and/or max=N".to_owned())?;
        let parsed = value
            .trim()
            .parse::<u64>()
            .map_err(|_| "length validation bounds must be unsigned integers".to_owned())?;
        match key.trim() {
            "min" => min = Some(parsed),
            "max" => max = Some(parsed),
            other => return Err(format!("unsupported length validation option '{other}'")),
        }
    }
    if min.is_none() && max.is_none() {
        return Err("length validation needs at least min=N or max=N".to_owned());
    }
    // `min > max` can never be satisfied, and the generated smoke test's valid submission
    // would fail.
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        return Err(format!(
            "length validation's min ({min}) cannot be greater than its max ({max})"
        ));
    }

    let mut args = Vec::new();
    if let Some(min) = min {
        args.push(format!("min = {min}"));
    }
    if let Some(max) = max {
        args.push(format!("max = {max}"));
    }
    Ok(format!("length({})", args.join(", ")))
}

pub(super) const fn is_string_like(field: &Field) -> bool {
    matches!(
        field.kind,
        FieldKind::String | FieldKind::Text | FieldKind::RichText
    )
}

/// Strip a single layer of matching double or single quotes from a
/// `--default` value, tolerating an unquoted value. Shared by the
/// `String`/`Text` and `Enum` arms of [`sql_default_literal`], which both
/// accept `field=value`, `field="value"`, and `field='value'` equivalently.
pub(super) fn unquote_default_value(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(value)
}

/// Check that a `--default` value's *significant* digits fit a
/// `NUMERIC(precision,scale)` column, so a decimal default never generates a
/// migration that fails at apply time with a Postgres "numeric field
/// overflow" (integer part too wide) — or silently gets rounded away
/// (fractional part too precise), which would defeat the entire point of a
/// field type that exists to avoid silent precision loss.
///
/// `value` is assumed to already be a plain (non-scientific-notation),
/// finite numeric string — the caller checks that first. Trailing/leading
/// zeros are trimmed before counting: `"1.500"` has one significant
/// fractional digit (5), not three, and `"007"` has one significant integer
/// digit, matching Postgres's own `NUMERIC` digit-counting semantics.
pub(super) fn validate_decimal_default_fits(
    value: &str,
    precision: u32,
    scale: u32,
) -> Result<(), String> {
    let unsigned = value
        .strip_prefix('-')
        .or_else(|| value.strip_prefix('+'))
        .unwrap_or(value);
    let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));

    let frac_digits = frac_part.trim_end_matches('0').len();
    if frac_digits > scale as usize {
        return Err(format!(
            "decimal default '{value}' has {frac_digits} fractional digit(s), but \
             decimal{{{precision},{scale}}} only allows {scale}"
        ));
    }

    let int_digits = int_part.trim_start_matches('0').len();
    let max_int_digits = precision - scale;
    if int_digits > max_int_digits as usize {
        return Err(format!(
            "decimal default '{value}' has {int_digits} integer digit(s), but \
             decimal{{{precision},{scale}}} only allows {max_int_digits}"
        ));
    }

    Ok(())
}

pub(super) fn sql_default_literal(
    field: &Field,
    value: &str,
    backend: DatabaseBackend,
) -> Result<String, String> {
    match field.kind {
        FieldKind::Bool => match value.to_ascii_lowercase().as_str() {
            "true" => Ok("TRUE".to_owned()),
            "false" => Ok("FALSE".to_owned()),
            _ => Err("bool defaults must be true or false".to_owned()),
        },
        FieldKind::String | FieldKind::Text | FieldKind::RichText => {
            let unquoted = unquote_default_value(value);
            Ok(format!("'{}'", unquoted.replace('\'', "''")))
        }
        FieldKind::I32 => value
            .parse::<i32>()
            .map(|_| value.to_owned())
            .map_err(|_| "i32 defaults must fit the SQL INTEGER range".to_owned()),
        FieldKind::I64 => value
            .parse::<i64>()
            .map(|_| value.to_owned())
            .map_err(|_| "integer defaults must be valid integers".to_owned()),
        FieldKind::F32 | FieldKind::F64 => value
            .parse::<f64>()
            .map(|_| value.to_owned())
            .map_err(|_| "float defaults must be valid numbers".to_owned()),
        FieldKind::Decimal { precision, scale } => {
            let parsed: f64 = value
                .parse()
                .map_err(|_| "decimal defaults must be valid numbers".to_owned())?;
            if !parsed.is_finite() {
                return Err("decimal defaults must be finite numbers (not NaN/infinity)".to_owned());
            }
            if value.contains(['e', 'E']) {
                return Err(
                    "decimal defaults must be written in plain notation (e.g. '19.99'), \
                     not scientific notation"
                        .to_owned(),
                );
            }
            validate_decimal_default_fits(value, precision, scale)?;
            match backend {
                // The original string, not `parsed.to_string()`: an unquoted literal is valid
                // `NUMERIC` SQL even when it does not round-trip through `f64`.
                DatabaseBackend::Postgres => Ok(value.to_owned()),
                // On SQLite the column is `TEXT`, so the default must be a quoted literal:
                // unquoted, `DEFAULT 0.10` is stored as `0.1`, or in scientific notation for a
                // wide value, which `Decimal::from_str` cannot read. It must also be the
                // normalized text `SqliteDecimal` writes, or a `find_by_…` or unique index would
                // treat `0.10` and `0.1` as different values (#1924).
                DatabaseBackend::Sqlite => {
                    use autumn_web::reexports::rust_decimal::Decimal;
                    let decimal = value.parse::<Decimal>().map_err(|err| {
                        format!(
                            "decimal default '{value}' is not representable as a \
                             rust_decimal::Decimal, the Rust type a SQLite decimal \
                             column round-trips through: {err}"
                        )
                    })?;
                    Ok(format!("'{}'", decimal.normalize()))
                }
            }
        }
        FieldKind::Json => {
            serde_json::from_str::<serde_json::Value>(value)
                .map_err(|err| format!("json default '{value}' is not valid JSON: {err}"))?;
            // Not unquoted like the `String` arm: JSON carries its own quoting, so stripping a
            // layer would corrupt a JSON string default (`note:json="hi"`). Postgres casts a
            // quoted literal to `JSONB` in a `DEFAULT` clause without an explicit `::jsonb`.
            Ok(format!("'{}'", value.replace('\'', "''")))
        }
        FieldKind::Uuid
        | FieldKind::NaiveDateTime
        | FieldKind::DateTime
        | FieldKind::Date
        | FieldKind::Time
        | FieldKind::Bytea
        | FieldKind::Attachment
        | FieldKind::References
        // A slug is always derived from its `from` field (#1260).
        | FieldKind::Slug
        // A position is always assigned by the repository on insert (#1358).
        | FieldKind::Position
        // A commentable counter has only the migration's own `DEFAULT 0` (#1367).
        | FieldKind::Commentable => Err(format!(
            "defaults for {} fields are not supported by `autumn generate` yet",
            field.rust_type()
        )),
        FieldKind::Enum => {
            let unquoted = unquote_default_value(value);
            if field.variants.iter().any(|v| v == unquoted) {
                Ok(format!("'{unquoted}'"))
            } else {
                Err(format!(
                    "'{unquoted}' is not a variant of this enum; expected one of: {}",
                    field.variants.join(", ")
                ))
            }
        }
    }
}
