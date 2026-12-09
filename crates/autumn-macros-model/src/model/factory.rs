//! Factory fake value expressions.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Field;

use autumn_macros_support::schema::{has_attr, is_option_type};

use super::serde_adapters::ty_last_ident;
use super::time_fields::{JiffTime, TimeColumn, jiff_time_type, option_inner_type};

/// Infer the fake-data expression for a factory field when `.fake()` is active.
///
/// Selection order (per issue #1343):
/// 1. **Name-based rules** — for `String` targets, the field identifier
///    (case-insensitive, `contains` unless noted) picks a specialized generator
///    (`email`, `url`, `title`, `body`, `slug`, …). Numeric/temporal/decimal
///    fields already map cleanly from their type, so name hints for them
///    coincide with the type fallback and need no special-casing.
/// 2. **Type fallback** — the Rust type of the field maps to the natural
///    generator (`String` → `sentence()`, integers → `int_range`, `bool` →
///    `boolean()`, `Decimal` → `decimal()`, `DateTime` → `recent_datetime()`,
///    `Uuid` → `uuid()`, …).
/// 3. `Option<T>` wraps the inner expression in `Some(..)`.
///
/// The `decimal_shape` parameter carries the declared `decimal{p,s}` from a
/// `#[decimal_shape(precision = p, scale = s)]` field attribute (issue #2597),
/// parsed by [`field_decimal_shape`]; a shaped `Decimal`/`SqliteDecimal`
/// field draws from `fake::decimal_with(p, s)` so every value fits the column
/// by construction. `None` keeps the untyped `fake::decimal()`.
///
/// Returns `None` when no sensible fake value can be produced — the caller then
/// leaves the field at its `Default::default()` value. This function must NEVER
/// emit an expression that fails to compile: when unsure, return `None`.
pub(super) fn fake_expr_for_field(
    ident: &syn::Ident,
    ty: &syn::Type,
    decimal_shape: Option<(u32, u32)>,
) -> Option<TokenStream> {
    let raw = ident.to_string();
    let name = raw.strip_prefix("r#").unwrap_or(&raw).to_ascii_lowercase();

    // Option<T>: fake the inner value, wrap in Some.
    if let Some(inner) = option_inner_type(ty) {
        let inner_expr = fake_expr_core(&name, inner, decimal_shape)?;
        return Some(quote! { ::core::option::Option::Some(#inner_expr) });
    }

    fake_expr_core(&name, ty, decimal_shape)
}

/// Core inference over a non-`Option` target type. See [`fake_expr_for_field`].
pub(super) fn fake_expr_core(
    name: &str,
    ty: &syn::Type,
    decimal_shape: Option<(u32, u32)>,
) -> Option<TokenStream> {
    let last = ty_last_ident(ty)?;
    match last.as_str() {
        "String" => Some(fake_string_expr(name)),
        "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "u128" | "i128" | "usize"
        | "isize" => {
            let cast = format_ident!("{last}");
            // Default numeric range covers the name-based hints (count/age/qty →
            // small non-negative ints). `int_range` works in `i64`, so pick an
            // upper bound that both fits `i64` and stays inside the target type:
            // for the narrow `i8`/`u8` types the default 1000 would overflow the
            // `as` cast (`1000 as u8 == 232`, `1000 as i8 == -24`), so clamp to
            // that type's own maximum. All wider types keep the 1000 default.
            let hi: i64 = match last.as_str() {
                "i8" => i64::from(i8::MAX),
                "u8" => i64::from(u8::MAX),
                _ => 1000,
            };
            Some(quote! { (::autumn_web::fake::int_range(0, #hi) as #cast) })
        }
        "f32" | "f64" => {
            let cast = format_ident!("{last}");
            Some(quote! { (::autumn_web::fake::decimal_f64() as #cast) })
        }
        "bool" => Some(quote! { ::autumn_web::fake::boolean() }),
        // Issue #2597: a shaped decimal draws from `fake::decimal_with(p, s)`
        // so factory values fit the declared `decimal{p,s}` by construction.
        "Decimal" => Some(decimal_shape.map_or_else(
            || quote! { ::autumn_web::fake::decimal() },
            |(p, s)| quote! { ::autumn_web::fake::decimal_with(#p, #s) },
        )),
        "Uuid" => Some(quote! { ::autumn_web::fake::uuid() }),
        // The SQLite newtypes (issue #1924) wrap exactly those values. Without
        // these arms every faked row falls back to `Default` — one shared nil
        // UUID, which collides on a `:unique` column the first time twice.
        "SqliteDecimal" => Some(decimal_shape.map_or_else(
            || quote! { ::autumn_web::fake::decimal().into() },
            |(p, s)| quote! { ::autumn_web::fake::decimal_with(#p, #s).into() },
        )),
        "SqliteUuid" => Some(quote! { ::autumn_web::fake::uuid().into() }),
        _ if jiff_time_type(ty).is_some() => jiff_time_fake_expr(ty),
        _ => None,
    }
}

/// The fake value for a `jiff` time field (see [`jiff_time_type`]), drawn
/// from `fake::recent_datetime()` read as UTC.
pub(super) fn jiff_time_fake_expr(ty: &syn::Type) -> Option<TokenStream> {
    let civil = quote! {
        ::autumn_web::time::tz::TimeZone::UTC.to_datetime(::autumn_web::fake::recent_datetime())
    };
    match jiff_time_type(ty)? {
        JiffTime::Column(TimeColumn::Timestamp) => {
            Some(quote! { ::autumn_web::fake::recent_datetime() })
        }
        JiffTime::Column(TimeColumn::DateTime) => Some(civil),
        JiffTime::Column(TimeColumn::Date) => Some(quote! { #civil.date() }),
        // Issue #3405: a scaffold `time` column. Whole seconds, so the edit
        // form shows the stored value without a fraction.
        JiffTime::Column(TimeColumn::Time) => Some(quote! {{
            let __autumn_time = #civil.time();
            __autumn_time
                .with()
                .subsec_nanosecond(0)
                .build()
                .unwrap_or(__autumn_time)
        }}),
        JiffTime::Zoned => None,
    }
}

/// Choose a string generator from the field name (name-based rules for #1343).
pub(super) fn fake_string_expr(name: &str) -> TokenStream {
    if name.contains("email") {
        quote! { ::autumn_web::fake::email() }
    } else if name == "username" || name.contains("user_name") {
        quote! { ::autumn_web::fake::username() }
    } else if name.contains("url") || name.contains("link") || name.contains("website") {
        quote! { ::autumn_web::fake::url() }
    } else if name.contains("slug") {
        quote! {{
            let __autumn_slug = ::autumn_web::fake::words(3);
            __autumn_slug
                .split_whitespace()
                .collect::<::std::vec::Vec<&str>>()
                .join("-")
        }}
    } else if name.contains("body")
        || name.contains("content")
        || name.contains("description")
        || name.contains("summary")
        || name.contains("bio")
        || name.contains("text")
    {
        quote! { ::autumn_web::fake::paragraph() }
    } else if name.contains("first_name") || name.contains("firstname") {
        quote! { ::autumn_web::fake::first_name() }
    } else if name.contains("last_name") || name.contains("lastname") || name.contains("surname") {
        quote! { ::autumn_web::fake::last_name() }
    } else if name == "name" {
        quote! { ::autumn_web::fake::name() }
    } else if name.contains("title") || name.contains("name") {
        quote! { ::autumn_web::fake::words(3) }
    } else {
        quote! { ::autumn_web::fake::sentence() }
    }
}

/// Validate that every `#[factory_assoc(...)]` attribute contains a valid Ident.
///
/// Returns a compile error token stream on the first malformed attribute so the
/// user gets a clear diagnostic instead of silent fallback-to-normal-field behavior.
pub(super) fn validate_factory_assoc_attrs(fields: &[&Field]) -> Option<TokenStream> {
    for field in fields {
        for attr in &field.attrs {
            if attr.path().is_ident("factory_assoc") {
                // Reject unparseable attribute argument.
                if let Err(err) = attr.parse_args::<syn::Ident>() {
                    return Some(err.to_compile_error());
                }
                // Reject Option<T> fields — the factory uses Option<T> itself to
                // represent "not yet set vs. explicit value", so Option<Option<T>>
                // would be generated, leading to an arm-type mismatch in create().
                if is_option_type(&field.ty) {
                    return Some(
                        syn::Error::new_spanned(
                            attr,
                            "#[factory_assoc] cannot be applied to an Option<T> field; \
                             factory_assoc is designed for non-nullable FK fields (e.g. i64). \
                             Use a plain field setter to supply a nullable association.",
                        )
                        .to_compile_error(),
                    );
                }
            }
        }
    }
    None
}

/// True if a field has `#[id]`, `#[default]`, `#[lock_version]`, or
/// `#[position]` — all four are excluded from the `NewX` insert type (and,
/// via `fields_for_new`, from `UpdateX` too — `#[lock_version]` is the one
/// exception, re-added to `UpdateX` separately as a plain required field).
///
/// `#[lock_version]` fields are excluded because the DB column must carry a
/// `DEFAULT 0` constraint; the initial version is always zero and is never
/// supplied by the caller on insert. `#[position]` fields (issue #1358) are
/// excluded because the generated repository assigns the next contiguous
/// value on insert and only ever changes it through `move_to`/`move_before`/
/// `move_after`/`move_up`/`move_down` — never a direct create/update payload,
/// which would let a caller silently break the contiguous invariant.
pub(super) fn excluded_from_new(field: &Field) -> bool {
    has_attr(field, "id")
        || has_attr(field, "default")
        || has_attr(field, "lock_version")
        || has_attr(field, "position")
}
