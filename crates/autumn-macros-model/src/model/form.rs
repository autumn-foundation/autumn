//! Form model generation.

use proc_macro2::TokenStream;
use quote::quote;
use syn::Field;

use autumn_macros_support::schema::{
    apply_serde_rename_all_rule, field_serde_serialize_rename, is_option_type, type_name_str,
};

use super::time_fields::{JiffTime, TimeColumn, jiff_time_type};

/// Convert a `snake_case` identifier to `PascalCase`.
pub(super) fn pascal_case(s: &str) -> String {
    // Strip the raw-identifier prefix so `r#type` produces `Type`, not `R#type`.
    let s = s.strip_prefix("r#").unwrap_or(s);
    s.split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_uppercase().to_string() + &chars.collect::<String>()
            })
        })
        .collect()
}

/// Humanize a `snake_case` field name into a `<label>`-friendly title
/// (e.g. `published_at` -> `"Published At"`). Mirrors the scaffold's
/// `humanize_label` so a derived form and a hand-written one read alike.
pub(super) fn humanize_field_label(name: &str) -> String {
    let name = name.strip_prefix("r#").unwrap_or(name);
    name.split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_uppercase().to_string() + &chars.collect::<String>()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Emit the `::autumn_web::form::FieldControl` expression for a model field,
/// derived from its (Option-unwrapped) Rust type. `nullable` is `true` for
/// `Option<...>` fields.
///
/// The mapping mirrors the scaffold's `render_changeset_form_inputs` control
/// selection (#1131): strings/UUID -> text, integers -> stepped number,
/// floats/decimals -> free-step number, `bool` -> checkbox (nullable `bool` ->
/// a tri-state select so `NULL` stays reachable), dates/datetimes -> the
/// corresponding pickers. Unrecognized types (e.g. user enums) fall back to a
/// plain text control; callers can promote them to a `Select` via
/// `FormFor::override_field` (which is exactly what the scaffold does for enum
/// columns, whose variants it knows statically).
pub(super) fn form_control_tokens(inner_ty: &syn::Type, nullable: bool) -> TokenStream {
    let name = type_name_str(inner_ty);
    match name.as_str() {
        "bool" => {
            if nullable {
                quote! {
                    ::autumn_web::form::FieldControl::Select {
                        options: ::std::vec![
                            (::std::string::String::from(""), ::std::string::String::from("— Unset —")),
                            (::std::string::String::from("true"), ::std::string::String::from("Yes")),
                            (::std::string::String::from("false"), ::std::string::String::from("No")),
                        ],
                    }
                }
            } else {
                quote! { ::autumn_web::form::FieldControl::Checkbox }
            }
        }
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128"
        | "usize" => quote! {
            ::autumn_web::form::FieldControl::Number {
                step: ::core::option::Option::Some(::std::string::String::from("1")),
            }
        },
        "f32" | "f64" | "Decimal" | "BigDecimal" | "SqliteDecimal" => quote! {
            ::autumn_web::form::FieldControl::Number {
                step: ::core::option::Option::Some(::std::string::String::from("any")),
            }
        },
        // `<input type="datetime-local">` posts an offsetless wall-clock value. Each
        // `jiff` type that gets the picker has a sound reading of that shape, wired to
        // a matching tolerant deserializer (see `datetime_local_serde_attr`): UTC for a
        // `Timestamp`, the server's zone for a `ZonedDateTime`, and the value itself
        // for a civil date-time. `<input type="time">` posts `HH:MM`, which
        // `civil::Time` reads (#3405).
        _ if jiff_time_type(inner_ty).is_some() => match jiff_time_type(inner_ty) {
            Some(JiffTime::Column(TimeColumn::Date)) => {
                quote! { ::autumn_web::form::FieldControl::Date }
            }
            Some(JiffTime::Column(TimeColumn::Time)) => {
                quote! { ::autumn_web::form::FieldControl::Time }
            }
            _ => quote! { ::autumn_web::form::FieldControl::DateTime },
        },
        // `String`/`str`/`Uuid` render as text, and so do unknown types
        // (user enums, JSON, custom newtypes) as a safe fallback; promote
        // via `.override_field(...)` where a richer control is known.
        _ => quote! { ::autumn_web::form::FieldControl::Text },
    }
}

/// Wrap a schema-building block so every `Decimal` property also admits a
/// JSON number (#3427).
pub(super) fn widen_decimals_tokens(body: &TokenStream) -> TokenStream {
    quote! {{
        let mut __autumn_schema = { #body };
        ::autumn_web::openapi::widen_decimal_request_properties(&mut __autumn_schema);
        __autumn_schema
    }}
}

/// For a `NewX` field whose column `form_for` renders as an HTML
/// `datetime-local` control (see `form_control_tokens`), emit the serde
/// attribute wiring the matching datetime-local-tolerant deserializer from
/// `autumn_web::form`.
///
/// `<input type="datetime-local">` posts an offsetless value (and not always
/// with seconds), which the default `Deserialize` for `Timestamp` rejects —
/// so a `form_for` submission would 400 before validation even when the
/// pre-filled value is untouched. The referenced helpers accept the browser
/// shape (`YYYY-MM-DDTHH:MM[:SS[.f]]`, interpreted as UTC for `Timestamp`
/// columns, as the server's wall clock for `ZonedDateTime` fields, and as is
/// for `civil::DateTime` columns); the first two also accept RFC 3339, so
/// JSON API create bodies posted to the same `NewX` keep decoding.
///
/// Returns `None` for every other field: such a column does not render a
/// `datetime-local` control in the first place (`form_control_tokens` falls
/// back to a text input), so it keeps its own `Deserialize`.
pub(super) fn datetime_local_serde_attr(ty: &syn::Type) -> Option<TokenStream> {
    let nullable = is_option_type(ty);
    let inner = if nullable {
        autumn_macros_support::schema::unwrap_single_generic(ty, "Option")?
    } else {
        ty.clone()
    };
    let base = match jiff_time_type(&inner)? {
        JiffTime::Column(TimeColumn::DateTime) => "deserialize_naive_datetime_local",
        JiffTime::Column(TimeColumn::Timestamp) => "deserialize_datetime_local_utc",
        JiffTime::Zoned => "deserialize_datetime_local_local",
        JiffTime::Column(TimeColumn::Date | TimeColumn::Time) => return None,
    };
    // `deserialize_with`'s value is a string serde parses into a path itself
    // (it never passes through this crate's own generic `::autumn_web`
    // token rewrite — see `crate_path`'s module doc, #1828), so it must be
    // built from the actively resolved crate name directly.
    let crate_root = autumn_macros_support::crate_path::escaped_target_path_segment(
        &autumn_macros_support::crate_path::current_target(),
    );
    if nullable {
        // `deserialize_with` disables serde's implicit missing-`Option`-field
        // -is-`None` handling; `default` restores it so a JSON body may still
        // omit the nullable column. (The `_option` helper itself maps a
        // present-but-empty form value to `None`.)
        let path = format!("::{crate_root}::form::{base}_option");
        Some(quote! { #[serde(default, deserialize_with = #path)] })
    } else {
        let path = format!("::{crate_root}::form::{base}");
        Some(quote! { #[serde(deserialize_with = #path)] })
    }
}

/// Emit `impl ::autumn_web::form::FormModel for #name` (issue #1135), listing
/// one `FormField` descriptor per user-editable column (the same
/// `fields_for_new` set the insertable `NewX` struct uses -- i.e. excluding the
/// primary key, `#[default]`, and `#[lock_version]` columns).
///
/// This is what lets `form_for::<T>(...)` render a whole form in one call: the
/// descriptor carries each field's name (the Rust identifier — the POST key
/// the generated `NewX`/`UpdateX` decode by), humanized label,
/// type-appropriate control, and `required` flag (derived from non-`Option`).
///
/// `rename_all_rule` is the struct-level `#[serde(rename_all = "...")]`
/// serialization rule, if any. When a column's serde-effective *serialized*
/// key differs from its identifier (field-level `#[serde(rename)]` wins over
/// `rename_all`, mirroring serde), the descriptor records that key as
/// `FormField::value_name` so `form_for`'s pre-fill lookup
/// (`Changeset::field_value`, which indexes the changeset's serialized data)
/// still finds the value — while the rendered input `name` stays the
/// identifier the insert struct expects.
pub(super) fn emit_form_model_impl(
    name: &syn::Ident,
    fields_for_new: &[&&Field],
    rename_all_rule: Option<&str>,
) -> TokenStream {
    let field_exprs: Vec<TokenStream> = fields_for_new
        .iter()
        .filter_map(|f| {
            let ident = f.ident.as_ref()?;
            let field_name = ident.to_string();
            let field_name = field_name.strip_prefix("r#").unwrap_or(&field_name);
            let label = humanize_field_label(field_name);
            let nullable = is_option_type(&f.ty);
            let inner = autumn_macros_support::schema::unwrap_single_generic(&f.ty, "Option")
                .unwrap_or_else(|| f.ty.clone());
            let control = form_control_tokens(&inner, nullable);
            let required = !nullable;
            let serialized_name = field_serde_serialize_rename(f).or_else(|| {
                rename_all_rule.and_then(|rule| apply_serde_rename_all_rule(rule, field_name))
            });
            let value_name = serialized_name
                .filter(|serialized| serialized != field_name)
                .map(|serialized| quote! { .with_value_name(#serialized) });
            Some(quote! {
                ::autumn_web::form::FormField::new(
                    #field_name,
                    #label,
                    #control,
                    #required,
                )
                #value_name
            })
        })
        .collect();

    quote! {
        impl ::autumn_web::form::FormModel for #name {
            fn form_fields() -> ::std::vec::Vec<::autumn_web::form::FormField> {
                ::std::vec![
                    #(#field_exprs),*
                ]
            }
        }
    }
}
