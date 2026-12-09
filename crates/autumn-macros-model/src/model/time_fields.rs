//! Time and decimal column types.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Field;

/// A `jiff` date or time value, recognised by a field's type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JiffTime {
    /// A value `#[model]` stores in a column, through an `autumn_web::db`
    /// wrapper.
    Column(TimeColumn),
    /// `jiff::ZonedDateTime`: a form value in the server's zone, with no
    /// column type of its own.
    Zoned,
}

/// A date or time column type, and the `autumn_web::db` wrapper Diesel binds
/// and loads it through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TimeColumn {
    /// `jiff::Timestamp` (`TIMESTAMPTZ`).
    Timestamp,
    /// `jiff::civil::DateTime` (`TIMESTAMP`).
    DateTime,
    /// `jiff::civil::Date` (`DATE`).
    Date,
    /// `jiff::civil::Time` (`TIME`).
    Time,
}

impl TimeColumn {
    /// The wrapper path for a column of this type, nullable or not.
    fn wrapper(self, nullable: bool) -> TokenStream {
        let name = match (self, nullable) {
            (Self::Timestamp, false) => "SqlTimestamp",
            (Self::DateTime, false) => "SqlDateTime",
            (Self::Date, false) => "SqlDate",
            (Self::Time, false) => "SqlTime",
            (Self::Timestamp, true) => "SqlNullableTimestamp",
            (Self::DateTime, true) => "SqlNullableDateTime",
            (Self::Date, true) => "SqlNullableDate",
            (Self::Time, true) => "SqlNullableTime",
        };
        let ident = format_ident!("{name}");
        quote! { ::autumn_web::db::#ident }
    }
}

/// The `jiff` time type `ty` names, read off its last path segment and the
/// segment before it. `Option` is not unwrapped.
///
/// - `Timestamp` and `ZonedDateTime`: bare, or after `jiff::` or `time::`
///   (`autumn_web::time::Timestamp`).
/// - `DateTime` with no generic arguments, `Date` and `Time`: bare, or after
///   `civil::`. A generic `DateTime<Tz>` is another crate's type.
///
/// Any other qualifier leaves the type alone, so an application type that
/// shares one of these names opts out by being written with its path
/// (`crate::Date`, `self::Time`).
pub(super) fn jiff_time_type(ty: &syn::Type) -> Option<JiffTime> {
    let syn::Type::Path(tp) = ty else {
        return None;
    };
    if tp.qself.is_some() {
        return None;
    }
    let last = tp.path.segments.last()?;
    if !matches!(last.arguments, syn::PathArguments::None) {
        return None;
    }
    let parent = tp
        .path
        .segments
        .iter()
        .rev()
        .nth(1)
        .map(|segment| segment.ident.to_string());
    let instant_path = matches!(parent.as_deref(), None | Some("jiff" | "time"));
    let civil_path = matches!(parent.as_deref(), None | Some("civil"));
    match last.ident.to_string().as_str() {
        "Timestamp" if instant_path => Some(JiffTime::Column(TimeColumn::Timestamp)),
        "ZonedDateTime" if instant_path => Some(JiffTime::Zoned),
        "DateTime" if civil_path => Some(JiffTime::Column(TimeColumn::DateTime)),
        "Date" if civil_path => Some(JiffTime::Column(TimeColumn::Date)),
        "Time" if civil_path => Some(JiffTime::Column(TimeColumn::Time)),
        _ => None,
    }
}

/// The time column a field of type `ty` stores, and whether it is nullable
/// (`Option<…>`).
pub(super) fn time_column(ty: &syn::Type) -> Option<(TimeColumn, bool)> {
    let (inner, nullable) = option_inner_type(ty).map_or((ty, false), |inner| (inner, true));
    match jiff_time_type(inner)? {
        JiffTime::Column(column) => Some((column, nullable)),
        JiffTime::Zoned => None,
    }
}

/// The Diesel mapping for a time field: its value is bound and loaded
/// through the matching `autumn_web::db` wrapper. `read` adds
/// `deserialize_as` for the model's own struct, which Diesel also loads
/// rows into; the write-only structs need `serialize_as` alone.
pub(super) fn time_column_diesel_attr(ty: &syn::Type, read: bool) -> Option<TokenStream> {
    let (column, nullable) = time_column(ty)?;
    let wrapper = column.wrapper(nullable);
    Some(if read {
        quote! { #[diesel(serialize_as = #wrapper, deserialize_as = #wrapper)] }
    } else {
        quote! { #[diesel(serialize_as = #wrapper)] }
    })
}

/// For a field typed with a `chrono` date or time (optionally in an
/// `Option`), the message naming the `jiff` type to use instead.
pub(super) fn legacy_chrono_time_hint(ty: &syn::Type) -> Option<String> {
    let inner = option_inner_type(ty).unwrap_or(ty);
    let syn::Type::Path(tp) = inner else {
        return None;
    };
    let last = tp.path.segments.last()?;
    let generic = !matches!(last.arguments, syn::PathArguments::None);
    let replacement = match last.ident.to_string().as_str() {
        "NaiveDateTime" => "`autumn_web::time::civil::DateTime`",
        "NaiveDate" => "`autumn_web::time::civil::Date`",
        "NaiveTime" => "`autumn_web::time::civil::Time`",
        "DateTime" if generic => {
            "`autumn_web::time::Timestamp` (or `autumn_web::time::ZonedDateTime` for a \
             form-only value in the server's zone)"
        }
        _ => return None,
    };
    Some(format!(
        "`#[model]` stores dates and times as `jiff` values: use {replacement} \
         instead of the `chrono` type"
    ))
}

/// Reject a `chrono` date or time field, naming the `jiff` type to use.
pub(super) fn validate_time_field(field: &syn::Field) -> syn::Result<()> {
    legacy_chrono_time_hint(&field.ty)
        .map_or(Ok(()), |hint| Err(syn::Error::new_spanned(&field.ty, hint)))
}

/// The inner type `T` of an `Option<T>`, if `ty` is an `Option`.
pub(super) fn option_inner_type(ty: &syn::Type) -> Option<&syn::Type> {
    if let syn::Type::Path(tp) = ty {
        let seg = tp.path.segments.last()?;
        if seg.ident != "Option" {
            return None;
        }
        if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
            for arg in &args.args {
                if let syn::GenericArgument::Type(inner) = arg {
                    return Some(inner);
                }
            }
        }
    }
    None
}

/// Parse the declared `decimal{p,s}` shape from a field's
/// `#[decimal_shape(precision = p, scale = s)]` attribute (issue #2597).
///
/// The attribute is emitted by the `autumn generate` model renderer for
/// `decimal{p,s}` fields; the Rust type (`Decimal`/`SqliteDecimal`) carries
/// no precision/scale, so the factory `.fake()` cannot do better without it.
///
/// Malformed spellings (unknown keys, missing or non-integer values) return
/// `None`: the field then falls back to the untyped `fake::decimal()`,
/// exactly as before this attribute existed. The macro's fake inference must
/// never fail expansion on a best-effort hint, so silent fallback — not a
/// compile error — is the correct failure mode here.
pub(super) fn field_decimal_shape(field: &Field) -> Option<(u32, u32)> {
    for attr in field
        .attrs
        .iter()
        .filter(|a| a.path().is_ident("decimal_shape"))
    {
        let mut precision = None;
        let mut scale = None;
        let parsed = attr
            .parse_nested_meta(|meta| {
                if meta.path.is_ident("precision") {
                    let lit: syn::LitInt = meta.value()?.parse()?;
                    precision = lit.base10_parse::<u32>().ok();
                    Ok(())
                } else if meta.path.is_ident("scale") {
                    let lit: syn::LitInt = meta.value()?.parse()?;
                    scale = lit.base10_parse::<u32>().ok();
                    Ok(())
                } else {
                    Err(meta
                        .error("unsupported decimal_shape key (expected `precision` or `scale`)"))
                }
            })
            .is_ok();
        if !parsed {
            continue;
        }
        if let (Some(p), Some(s)) = (precision, scale) {
            return Some((p, s));
        }
    }
    None
}
