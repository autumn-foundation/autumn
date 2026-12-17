//! Render the form model of a scaffolded resource.

use std::collections::BTreeMap;

use autumn_web::config::DatabaseBackend;

use crate::generate::dsl::{Field, FieldKind};
use crate::generate::naming::pascal;

use super::changeset::is_constrained_required_numeric;

/// The `parse_local_datetime` helper the generated `into_new` uses to turn a
/// browser `datetime-local` string (`YYYY-MM-DDTHH:MM`, seconds optional) back
/// into an `autumn_web::time::civil::DateTime`. Emitted only when the model has
/// a `NaiveDateTime`/`DateTime` field.
pub(super) const PARSE_LOCAL_DATETIME_FN: &str = r#"
/// Parse a browser `datetime-local` value (`YYYY-MM-DDTHH:MM`, seconds and
/// fractional seconds optional) into a civil date-time. A malformed value is
/// a 400 (undecodable input) rather than a field validation error.
///
/// Accepts a trailing `%.f` so a value pre-filled from a stored row (see the
/// generated `From<&Row>` impl, which formats with fractional seconds) round-
/// trips exactly on a no-op resubmit instead of being silently truncated to
/// whole seconds — the generated `update` handler writes every column back
/// unconditionally, so any precision lost here would corrupt the stored value.
fn parse_local_datetime(value: &str) -> AutumnResult<autumn_web::time::civil::DateTime> {
    use autumn_web::time::civil::DateTime;
    DateTime::strptime("%Y-%m-%dT%H:%M:%S%.f", value)
        .or_else(|_| DateTime::strptime("%Y-%m-%dT%H:%M", value))__IMPORT_DATETIME_FORMAT__
        .map_err(|err| AutumnError::bad_request_msg(format!("invalid datetime: {err}")))
}
"#;

/// The `parse_utc_datetime` helper for a `DateTime` (`Timestamp`) field: the
/// browser sends a wall-clock value, which the column stores as UTC. Emitted
/// after [`PARSE_LOCAL_DATETIME_FN`], only when the model has such a field.
pub(super) const PARSE_UTC_DATETIME_FN: &str = r#"
/// Parse a browser `datetime-local` value as a UTC wall-clock time. A value
/// outside the supported range is a 400, like a malformed one.
fn parse_utc_datetime(value: &str) -> AutumnResult<autumn_web::time::Timestamp> {
    let local = parse_local_datetime(value)?;
    autumn_web::time::tz::TimeZone::UTC
        .to_timestamp(local)
        .map_err(|err| AutumnError::bad_request_msg(format!("invalid datetime: {err}")))
}
"#;

/// The extra datetime format a `--import` scaffold accepts (issue #1393).
///
/// The CSV export writes a timestamp with its `Display`: `2026-08-26T12:00:00`
/// for a civil column and `2026-08-26T12:00:00Z` for a TZ-aware one. Files
/// exported by apps built on chrono separate date and time with a SPACE and
/// end a TZ-aware value with ` UTC`. Without these arms a file this app
/// exported would fail to re-import on exactly the column it had just written
/// — the round trip the import promises. Spliced into
/// `PARSE_LOCAL_DATETIME_FN` only under `--import`, so a scaffold without the
/// flag emits the plain helper.
pub(super) const IMPORT_DATETIME_FORMAT_ARM: &str = r#"
        // The CSV export's formats, so an exported file re-imports on this
        // column. A TZ-aware value ends in `Z` (or ` UTC` in an older export);
        // the zone is redundant on the way back in, because the caller
        // re-attaches UTC. Harmless for the browser path, which never sends
        // these shapes.
        .or_else(|_| {
            let bare = value
                .strip_suffix(" UTC")
                .or_else(|| value.strip_suffix('Z'))
                .unwrap_or(value);
            DateTime::strptime("%Y-%m-%dT%H:%M:%S%.f", bare)
                .or_else(|_| DateTime::strptime("%Y-%m-%d %H:%M:%S%.f", bare))
        })"#;

/// The generated pieces backing the changeset round-trip (issue #1124): the
/// public, validating `{Pascal}Form` struct, its fallible conversion into
/// `New{Pascal}` (the success branch), the `From<&{Pascal}>` used to seed the
/// edit-form changeset, and — when a datetime field is present — the shared
/// `parse_local_datetime` helper.
pub(super) struct ModelFormParts {
    /// `#[derive(...)] pub struct {Pascal}Form { ... }`
    pub(super) form_struct: String,
    /// The complete `into_new` function (async + `&state` when attachments).
    pub(super) into_new_fn: String,
    /// `impl From<&{Pascal}> for {Pascal}Form { ... }`
    pub(super) from_row_impl: String,
    /// `parse_local_datetime` (empty unless a datetime field exists).
    pub(super) datetime_helper: String,
}

/// Emit the validating form struct, its `New{Pascal}` conversion, and the
/// `From<&{Pascal}>` seed used by the edit form — the substrate for the
/// changeset round-trip (issue #1124).
///
/// The form struct deliberately mirrors the browser's wire shape (strings for
/// enums and datetimes, `#[serde(default)]` bools, `Option<String>` attachment
/// keys, native numerics) so a submission always *decodes* losslessly; the
/// declared `#[validate(...)]` rules then decide validity, and the fallible
/// `into_new` performs the enum/datetime/attachment parsing on the success
/// path (those remain 400s — undecodable input, not validation failures).
#[allow(
    clippy::too_many_lines,
    reason = "One match arm per field-kind widget — splitting it produces less \
              readable output, not more. See render_changeset_form_inputs's \
              module-level comment for the shared invariants."
)]
pub(super) fn render_model_form(
    pascal_name: &str,
    fields: &[Field],
    validations: &BTreeMap<String, Vec<String>>,
    // The parent foreign-key column under `--belongs-to` (issue #1323).
    parent_fk: Option<&str>,
    // Issue #1393: under `--import`, `parse_local_datetime` also accepts the CSV export's
    // datetime format.
    import: bool,
    // The form field types must match the model's, which differ for
    // `Uuid`/`Decimal` on SQLite (issue #1924).
    backend: DatabaseBackend,
) -> ModelFormParts {
    use std::fmt::Write;
    let mut struct_fields = String::new();
    let mut into_new = String::new();
    let mut from_row = String::new();
    let mut needs_datetime = false;
    let mut needs_utc_datetime = false;

    for f in fields {
        let name = &f.name;
        // A required numeric with a `{min,max}` range (issue #1388) is `Option<T>` on the form
        // (issue #1748): a native `T` pre-fills `0`, which passes `required` and any range
        // spanning zero although the user never typed it.
        let is_constrained_required_numeric = is_constrained_required_numeric(f);
        if is_constrained_required_numeric {
            // Rejects `None` server-side (a 422 with an inline error) instead of parsing `0`.
            let _ = writeln!(struct_fields, "    #[validate(required)]");
        }
        if let Some(rules) = validations.get(name) {
            for rule in rules {
                let _ = writeln!(struct_fields, "    #[validate({rule})]");
            }
        }
        // Issue #1323: the nested create form has no control for the parent key (the URL
        // carries it), so default it here; the nested handler overwrites it from the path.
        if parent_fk == Some(name.as_str()) {
            let _ = writeln!(struct_fields, "    #[serde(default)]");
        }
        if f.kind.is_attachment() {
            // Issue #1236: an attachment is not a urlencodable field, so it has no form field.
            // The handler streams the file part to the blob store and sets the column after
            // `into_new`. No `from_row` seed: browsers do not let a file input be repopulated.
            let _ = writeln!(into_new, "        {name}: None,");
        } else if f.kind == FieldKind::Bool {
            // An unchecked checkbox is absent from the submission; `#[serde(default)]` makes
            // that `false` instead of a "missing field" 400.
            if f.nullable {
                let _ = writeln!(struct_fields, "    pub {name}: Option<bool>,");
            } else {
                let _ = writeln!(
                    struct_fields,
                    "    #[serde(default)]\n    pub {name}: bool,"
                );
            }
            let _ = writeln!(into_new, "        {name}: form.{name},");
            let _ = writeln!(from_row, "            {name}: row.{name},");
        } else if f.kind == FieldKind::Bytea {
            // `serde_urlencoded` yields a string and `Vec<u8>` expects a sequence, so the form
            // carries `\x` + hex (issue #2330), as the CSV export does. UTF-8 would be lossy:
            // an edit-and-save would rewrite every non-UTF-8 byte.
            let bad_hex = format!(
                ".map_err(|err| autumn_web::AutumnError::bad_request_msg(format!(\"{name}: {{err}}\")))?"
            );
            if f.nullable {
                let _ = writeln!(struct_fields, "    pub {name}: Option<String>,");
                let _ = writeln!(
                    into_new,
                    "        {name}: form.{name}.as_deref().filter(|value| !value.trim().is_empty()).map(bytea_from_hex).transpose(){bad_hex},"
                );
                let _ = writeln!(
                    from_row,
                    "            {name}: row.{name}.as_deref().map(bytea_to_hex),"
                );
            } else {
                let _ = writeln!(struct_fields, "    pub {name}: String,");
                let _ = writeln!(
                    into_new,
                    "        {name}: bytea_from_hex(&form.{name}){bad_hex},"
                );
                let _ = writeln!(from_row, "            {name}: bytea_to_hex(&row.{name}),");
            }
        } else if matches!(f.kind, FieldKind::NaiveDateTime | FieldKind::DateTime) {
            // A `String` on the form (the browser's wire shape), so it always decodes;
            // `into_new` parses it. A `DateTime` (`Timestamp`) column reads the wall-clock value
            // as UTC and shows its UTC wall clock back.
            needs_datetime = true;
            let utc = f.kind == FieldKind::DateTime;
            needs_utc_datetime |= utc;
            let parse = if utc {
                "parse_utc_datetime"
            } else {
                "parse_local_datetime"
            };
            let wall_clock = |value: &str| {
                if utc {
                    format!("autumn_web::time::tz::TimeZone::UTC.to_datetime({value})")
                } else {
                    value.to_owned()
                }
            };
            if f.nullable {
                let _ = writeln!(struct_fields, "    pub {name}: Option<String>,");
                let _ = writeln!(
                    into_new,
                    "        {name}: form.{name}.as_deref().filter(|value| !value.is_empty())\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.map({parse})\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.transpose()?,"
                );
                let _ = writeln!(
                    from_row,
                    "            {name}: row.{name}.map(|dt| {}.strftime(\"%Y-%m-%dT%H:%M:%S%.f\").to_string()),",
                    wall_clock("dt")
                );
            } else {
                let _ = writeln!(struct_fields, "    pub {name}: String,");
                let _ = writeln!(into_new, "        {name}: {parse}(&form.{name})?,");
                let _ = writeln!(
                    from_row,
                    "            {name}: {}.strftime(\"%Y-%m-%dT%H:%M:%S%.f\").to_string(),",
                    wall_clock(&format!("row.{name}"))
                );
            }
        } else if let Some(enum_ty) = f.enum_type_name() {
            // Parsed in `into_new`; an out-of-set value is a 400 naming the field.
            let mut arms = String::new();
            for v in &f.variants {
                let _ = write!(arms, "{enum_ty}::{} => \"{v}\".to_string(), ", pascal(v));
            }
            if f.nullable {
                let _ = writeln!(struct_fields, "    pub {name}: Option<String>,");
                let _ = writeln!(
                    into_new,
                    "        {name}: form.{name}.as_deref()\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.map(|value| value.parse::<{enum_ty}>())\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.transpose()\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.map_err(|err| autumn_web::AutumnError::bad_request_msg(format!(\"{name}: {{err}}\")))?,"
                );
                let _ = writeln!(
                    from_row,
                    "            {name}: row.{name}.as_ref().map(|value| match value {{ {arms}}}),"
                );
            } else {
                let _ = writeln!(struct_fields, "    pub {name}: String,");
                let _ = writeln!(
                    into_new,
                    "        {name}: form.{name}.parse::<{enum_ty}>()\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.map_err(|err| autumn_web::AutumnError::bad_request_msg(format!(\"{name}: {{err}}\")))?,"
                );
                let _ = writeln!(
                    from_row,
                    "            {name}: match &row.{name} {{ {arms}}},"
                );
            }
        } else if f.kind == FieldKind::Json {
            // #1341: a `String` on the form (the `<textarea>`'s wire shape); `into_new` parses
            // it, and bad JSON is a 400 naming the field. A blank optional textarea is `None`;
            // a blank required one is rejected as invalid JSON.
            if f.nullable {
                let _ = writeln!(struct_fields, "    pub {name}: Option<String>,");
                let _ = writeln!(
                    into_new,
                    "        {name}: form.{name}.as_deref().filter(|value| !value.trim().is_empty())\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.map(|value| value.parse::<serde_json::Value>())\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.transpose()\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.map_err(|err| autumn_web::AutumnError::bad_request_msg(format!(\"{name}: {{err}}\")))?,"
                );
                let _ = writeln!(
                    from_row,
                    "            {name}: row.{name}.as_ref().map(ToString::to_string),"
                );
            } else {
                let _ = writeln!(struct_fields, "    pub {name}: String,");
                let _ = writeln!(
                    into_new,
                    "        {name}: form.{name}.parse::<serde_json::Value>()\n\
                     \x20\x20\x20\x20\x20\x20\x20\x20.map_err(|err| autumn_web::AutumnError::bad_request_msg(format!(\"{name}: {{err}}\")))?,"
                );
                let _ = writeln!(from_row, "            {name}: row.{name}.to_string(),");
            }
        } else if is_constrained_required_numeric {
            // `Option<T>`, as explained where `is_constrained_required_numeric` is bound above.
            // `range` checks the inner value when `Some`; `#[validate(required)]` rejects `None`.
            let rust_type = f.rust_type_for(backend);
            let _ = writeln!(struct_fields, "    pub {name}: Option<{rust_type}>,");
            let _ = writeln!(
                into_new,
                "        {name}: form.{name}.ok_or_else(|| autumn_web::AutumnError::bad_request_msg(\"{name}: is required\"))?,"
            );
            let _ = writeln!(from_row, "            {name}: Some(row.{name}),");
        } else if !f.nullable
            && matches!(
                f.kind,
                FieldKind::I32
                    | FieldKind::I64
                    | FieldKind::F32
                    | FieldKind::F64
                    | FieldKind::Uuid
                    | FieldKind::Decimal { .. }
                    | FieldKind::References
                    // `civil::Time::default()` is midnight (issue #3405), and
                    // `civil::Date::default()` is a real date.
                    | FieldKind::Time
                    | FieldKind::Date
            )
        {
            // A `String` on the form: `T::default()` (`0`, the nil UUID) looks like a real
            // value and would pre-fill the new form, accepting input the user never typed
            // (#1124). A nullable field defaults to `None`, which renders blank.
            let rust_type = f.rust_type_for(backend);
            let _ = writeln!(struct_fields, "    pub {name}: String,");
            let _ = writeln!(
                into_new,
                "        {name}: form.{name}.parse::<{rust_type}>()\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20.map_err(|err| autumn_web::AutumnError::bad_request_msg(format!(\"{name}: {{err}}\")))?,"
            );
            let _ = writeln!(from_row, "            {name}: row.{name}.to_string(),");
        } else {
            // Issue #1326: the edit form omits a state-machine column (it is transition-only),
            // so default it. The update `.set((…))` excludes the column anyway.
            if f.state_machine.is_some() {
                let _ = writeln!(struct_fields, "    #[serde(default)]");
            }
            // Strings and nullable scalars keep their native type: the default is blank.
            let _ = writeln!(
                struct_fields,
                "    pub {name}: {rust_type},",
                rust_type = f.rust_type_for(backend)
            );
            // A nullable `Date`/`time` is `Option` of a `Copy` value, which
            // `clippy::clone_on_copy` flags.
            let clone = if f.kind.is_temporal() { "" } else { ".clone()" };
            let _ = writeln!(into_new, "        {name}: form.{name}{clone},");
            let _ = writeln!(from_row, "            {name}: row.{name}{clone},");
        }
    }

    let form_struct = format!(
        "#[derive(serde::Deserialize, serde::Serialize, Default, validator::Validate, autumn_web::Input)]\n\
         #[input(submit = secured)]\n\
         pub struct {pascal_name}Form {{\n\
         {struct_fields}}}"
    );

    let into_new_fn = format!(
        "/// Convert the validated form into `New{pascal_name}` on the success\n\
         /// path. Enum/datetime parsing lives here (a bad value is a 400,\n\
         /// not a validation error — see `{pascal_name}Form`). Attachment\n\
         /// columns are seeded to `None` and set from the streamed upload by\n\
         /// the create/update handler.\n\
         fn into_new(form: &{pascal_name}Form) -> AutumnResult<New{pascal_name}> {{\n    \
         Ok(New{pascal_name} {{\n\
         {into_new}    }})\n\
         }}"
    );

    let from_row_impl = format!(
        "/// Seed a form changeset from a persisted row (edit-form GET).\n\
         impl From<&{pascal_name}> for {pascal_name}Form {{\n    \
         fn from(row: &{pascal_name}) -> Self {{\n        \
         Self {{\n\
         {from_row}        }}\n    \
         }}\n\
         }}"
    );

    let mut datetime_helper = if needs_datetime {
        PARSE_LOCAL_DATETIME_FN.replace(
            "__IMPORT_DATETIME_FORMAT__",
            if import {
                IMPORT_DATETIME_FORMAT_ARM
            } else {
                ""
            },
        )
    } else {
        String::new()
    };
    if needs_utc_datetime {
        datetime_helper.push_str(PARSE_UTC_DATETIME_FN);
    }

    ModelFormParts {
        form_struct,
        into_new_fn,
        from_row_impl,
        datetime_helper,
    }
}
