//! Parse derived-query method names and map their parameter types.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Ident, ItemTrait, TraitItem};

/// The error for a derived `delete_by_*` on a ledgered repository (#2319).
///
/// The derived delete is one bulk `UPDATE`. It records no revision, so the
/// ledger would not match the table.
pub(super) fn ledgered_derived_delete_error(trait_def: &ItemTrait) -> Option<syn::Error> {
    trait_def.items.iter().find_map(|item| {
        let TraitItem::Fn(method) = item else {
            return None;
        };
        let query = parse_query_name(&method.sig.ident.to_string())?;
        (query.prefix == "delete").then(|| {
            syn::Error::new_spanned(
                &method.sig.ident,
                "a ledgered repository cannot declare a derived `delete_by_*` method. It \
                 deletes in one bulk write and records no revision. Find the records. \
                 Then call `delete_by_id` or `delete_many`",
            )
        })
    })
}

/// Parse a derived query method name like `find_by_title_and_published`.
pub(super) struct DerivedQuery {
    pub(super) prefix: String,      // "find", "count", "delete", "exists"
    pub(super) fields: Vec<String>, // ["title", "published"]
    pub(super) combinator: String,  // "and" or "or"
}

pub(super) fn parse_query_name(name: &str) -> Option<DerivedQuery> {
    let prefixes = ["find", "count", "delete", "exists"];
    let prefix = prefixes.iter().find(|p| name.starts_with(*p))?;

    let rest = name.strip_prefix(prefix)?;
    let rest = rest.strip_prefix("_by_")?;

    // Split on _and_ or _or_
    let (fields, combinator) = if rest.contains("_and_") {
        if rest.contains("_or_") {
            return None; // Can't mix
        }
        let parts: Vec<String> = rest.split("_and_").map(String::from).collect();
        (parts, "and".to_string())
    } else if rest.contains("_or_") {
        let parts: Vec<String> = rest.split("_or_").map(String::from).collect();
        (parts, "or".to_string())
    } else {
        (vec![rest.to_string()], "and".to_string())
    };

    Some(DerivedQuery {
        prefix: (*prefix).to_string(),
        fields,
        combinator,
    })
}

/// The aggregate function a grouped-aggregate method computes (#1364).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum AggKind {
    Count,
    Sum,
    Avg,
    Min,
    Max,
}

impl AggKind {
    /// The bare aggregate keyword for diagnostics (`"count"`, `"sum"`, …).
    pub(super) const fn keyword(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Sum => "sum",
            Self::Avg => "avg",
            Self::Min => "min",
            Self::Max => "max",
        }
    }
}

/// Parse a grouped-aggregate method name into `(kind, numeric_col, group_col)`.
///
/// Recognized shapes (issue #1364):
/// - `count_grouped_by_<group_col>` → `(Count, None, group_col)`
/// - `sum_<col>_grouped_by_<group_col>` → `(Sum, Some(col), group_col)`
/// - `avg_<col>_grouped_by_<group_col>` → likewise for avg/min/max
///
/// Returns `None` when the name has no `_grouped_by_` segment at all (so the
/// caller can fall through to the ordinary derived-query surface). A name that
/// *does* contain `_grouped_by_` but is otherwise malformed returns
/// `Some((_, _, group_col))` only when well formed; malformedness is reported
/// separately by the caller via [`parse_grouped_aggregate_name`]'s companion
/// error path.
pub(super) fn parse_grouped_aggregate_name(
    name: &str,
) -> Option<(AggKind, Option<String>, String)> {
    let (left, group_col) = name.split_once("_grouped_by_")?;
    if group_col.is_empty() || group_col.contains("_grouped_by_") {
        return None;
    }
    if left == "count" {
        return Some((AggKind::Count, None, group_col.to_string()));
    }
    for (prefix, kind) in [
        ("sum_", AggKind::Sum),
        ("avg_", AggKind::Avg),
        ("min_", AggKind::Min),
        ("max_", AggKind::Max),
    ] {
        if let Some(col) = left.strip_prefix(prefix)
            && !col.is_empty()
        {
            return Some((kind, Some(col.to_string()), group_col.to_string()));
        }
    }
    None
}

/// Extract `(K, V)` from a declared `Vec<(K, V)>` return type.
pub(super) fn parse_vec_pair_type(ty: &syn::Type) -> Option<(syn::Type, syn::Type)> {
    let syn::Type::Path(p) = ty else { return None };
    let seg = p.path.segments.last()?;
    if seg.ident != "Vec" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &seg.arguments else {
        return None;
    };
    let syn::GenericArgument::Type(syn::Type::Tuple(tuple)) = args.args.first()? else {
        return None;
    };
    if tuple.elems.len() != 2 {
        return None;
    }
    let mut it = tuple.elems.iter();
    let k = it.next()?.clone();
    let v = it.next()?.clone();
    Some((k, v))
}

/// If `ty` is `Option<T>`, return the inner `T`.
pub(super) fn option_inner_type(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(p) = ty else { return None };
    let seg = p.path.segments.last()?;
    if seg.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &seg.arguments else {
        return None;
    };
    match args.args.first()? {
        syn::GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

/// True if `ty` is exactly the bare path identifier `ident` (e.g. `i64`), with
/// no generic arguments — used to enforce the exact width a `count`/`avg`
/// aggregate deserializes into (#1364 review).
pub(super) fn type_is_bare_ident(ty: &syn::Type, ident: &str) -> bool {
    let syn::Type::Path(p) = ty else { return false };
    if p.qself.is_some() {
        return false;
    }
    p.path
        .segments
        .last()
        .is_some_and(|s| s.ident == ident && s.arguments.is_empty())
}

/// True if `ty` is exactly `Option<inner>` where `inner` is the bare ident
/// `inner_ident` (e.g. `Option<f64>`).
pub(super) fn type_is_option_of(ty: &syn::Type, inner_ident: &str) -> bool {
    option_inner_type(ty).is_some_and(|inner| type_is_bare_ident(inner, inner_ident))
}

/// True if `ty` is a `timestamptz` group key, a `jiff` `Timestamp`. Used so
/// `.bucket()` truncation can be pinned to UTC (#1364). A civil `DateTime`
/// is a `timestamp` key and is not pinned.
pub(super) fn type_is_timestamptz_key(ty: &syn::Type) -> bool {
    let syn::Type::Path(p) = ty else {
        return false;
    };
    p.path
        .segments
        .last()
        .is_some_and(|s| s.ident == "Timestamp")
}

/// A `jiff` date or time type that a generated Diesel query binds and loads
/// through its `autumn_web::db` wrapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JiffTimeKind {
    Timestamp,
    DateTime,
    Date,
    Time,
}

impl JiffTimeKind {
    /// The kind of `ty`: `Timestamp`, a civil `DateTime` (written without
    /// generic arguments), or `Date` / `Time` written bare or after `civil::`.
    /// `None` for every other type, which binds as itself.
    pub(super) fn of(ty: &syn::Type) -> Option<Self> {
        let syn::Type::Path(p) = ty else {
            return None;
        };
        if p.qself.is_some() {
            return None;
        }
        let seg = p.path.segments.last()?;
        if !seg.arguments.is_empty() {
            return None;
        }
        let qualifier = p
            .path
            .segments
            .iter()
            .rev()
            .nth(1)
            .map(|s| s.ident.to_string());
        let civil_or_bare = matches!(qualifier.as_deref(), None | Some("civil"));
        match seg.ident.to_string().as_str() {
            "Timestamp" => Some(Self::Timestamp),
            "DateTime" => Some(Self::DateTime),
            "Date" if civil_or_bare => Some(Self::Date),
            "Time" if civil_or_bare => Some(Self::Time),
            _ => None,
        }
    }

    /// The `autumn_web::db` wrapper type.
    pub(super) fn wrapper(self) -> TokenStream {
        match self {
            Self::Timestamp => quote! { ::autumn_web::db::SqlTimestamp },
            Self::DateTime => quote! { ::autumn_web::db::SqlDateTime },
            Self::Date => quote! { ::autumn_web::db::SqlDate },
            Self::Time => quote! { ::autumn_web::db::SqlTime },
        }
    }

    /// The Diesel SQL type the wrapper binds as on Postgres.
    fn sql_type(self) -> TokenStream {
        let d = quote! { ::autumn_web::reexports::diesel::sql_types };
        match self {
            Self::Timestamp => quote! { #d::Timestamptz },
            Self::DateTime => quote! { #d::Timestamp },
            Self::Date => quote! { #d::Date },
            Self::Time => quote! { #d::Time },
        }
    }
}

/// Map a supported Rust type to its diesel `sql_types` path token, threading
/// `Option<T>` to `Nullable<…>`. Returns `None` for unsupported types.
pub(super) fn diesel_sql_type_for(ty: &syn::Type) -> Option<TokenStream> {
    match ty {
        syn::Type::Reference(r) => diesel_sql_type_for(&r.elem),
        syn::Type::Path(p) => {
            let seg = p.path.segments.last()?;
            let name = seg.ident.to_string();
            let d = quote! { ::autumn_web::reexports::diesel::sql_types };
            if name == "Option" {
                let inner = option_inner_type(ty)?;
                let inner_st = diesel_sql_type_for(inner)?;
                return Some(quote! { #d::Nullable<#inner_st> });
            }
            if let Some(kind) = JiffTimeKind::of(ty) {
                return Some(kind.sql_type());
            }
            let st = match name.as_str() {
                "i16" => quote! { #d::SmallInt },
                "i32" => quote! { #d::Integer },
                "i64" => quote! { #d::BigInt },
                "f32" => quote! { #d::Float },
                "f64" => quote! { #d::Double },
                "bool" => quote! { #d::Bool },
                "String" | "str" => quote! { #d::Text },
                "Uuid" => quote! { #d::Uuid },
                _ => return None,
            };
            Some(st)
        }
        _ => None,
    }
}

/// Map a supported numeric Rust type to the Postgres type name used to `CAST`
/// an aggregate result so it deserializes back into the declared value type
/// (Postgres widens `SUM`/`AVG`, so an explicit cast keeps the round-trip
/// exact). Returns `None` for unsupported types.
pub(super) fn pg_cast_type_for(ty: &syn::Type) -> Option<&'static str> {
    let syn::Type::Path(p) = ty else { return None };
    let name = p.path.segments.last()?.ident.to_string();
    let pg = match name.as_str() {
        "i16" => "smallint",
        "i32" => "integer",
        "i64" => "bigint",
        "f32" => "real",
        "f64" => "double precision",
        _ => return None,
    };
    Some(pg)
}

/// A parsed grouped-aggregate declaration (#1364).
///
/// Like [`FindOrCreateSpec`], this is emitted as an inherent method on the
/// `Pg*` struct — it returns a lazy `GroupedAggregate<'_, K, V>` builder rather
/// than a trait finder — so it lives in its own spec list.
pub(super) struct GroupedAggregateSpec {
    /// The declared method identifier, e.g. `sum_amount_grouped_by_user_id`.
    pub(super) fn_ident: Ident,
    /// The declared key type `K` (the group column's Rust type).
    pub(super) key_type: syn::Type,
    /// The declared value type `V`.
    pub(super) value_type: syn::Type,
    /// Diesel `sql_type` for the group-column key.
    pub(super) key_sql_type: TokenStream,
    /// Diesel `sql_type` for the aggregated value.
    pub(super) value_sql_type: TokenStream,
    /// The SQL aggregate expression, e.g. `COUNT(*)` or
    /// `CAST(SUM("amount") AS bigint)`.
    pub(super) agg_sql_expr: String,
    /// The group column name (quoted-identifier-safe bare name).
    pub(super) group_col: String,
    /// The aggregated numeric column name, if any (`None` for `count`). Guarded
    /// against at-rest encryption alongside the group column (#1364).
    pub(super) value_col: Option<String>,
    /// When set, generation emits a `compile_error!` with this message instead
    /// of a method.
    pub(super) error: Option<String>,
}

/// A parsed `find_or_create_by_<field>[_and_<field>...]` declaration (#1382).
///
/// Unlike the [`DerivedQuery`] finders, this is emitted as an inherent async
/// method on the `Pg*` struct (it returns `(Model, bool)` and takes an extra
/// `new` insert value), so it lives in its own spec list rather than the trait
/// method surface.
pub(super) struct FindOrCreateSpec {
    /// The declared method identifier, e.g. `find_or_create_by_slug`.
    pub(super) fn_ident: Ident,
    /// Lookup fields in declaration order, paired with the parameter type the
    /// user declared for each field.
    pub(super) lookup_params: Vec<(Ident, syn::Type)>,
    /// Subset of lookup fields whose parameter type is a string — routed
    /// through the encrypted-column registry encoder at runtime, matching the
    /// `find_by` derived-query surface (#805).
    pub(super) string_fields: std::collections::HashSet<String>,
    /// When set, generation emits a `compile_error!` with this message instead
    /// of a method (e.g. `_or_` was used, or a field lacks a matching
    /// parameter). Race-safety requires a single unique constraint, so `_or_`
    /// (which spans constraints) is rejected.
    pub(super) error: Option<String>,
}

/// A build-time refusal of a server-side predicate over a `#[confidential]`
/// column (issue #1771).
///
/// `#[model]` publishes every model's confidential columns as
/// `__AUTUMN_CONFIDENTIAL_COLUMNS`. This macro cannot see the model's fields, so
/// it emits a `const` that reads that list and fails const evaluation when the
/// column is sealed. Unlike the at-rest encryption guard above, which can only
/// be a runtime check, this one stops the build — which is the point: a sealed
/// column can never satisfy the predicate, so shipping it is never correct.
///
/// The message is composed here, where the method and column names are known.
///
/// The `const` is non-generic in every emission site (a fn body, a closure body,
/// an `async` block), so it is always evaluated eagerly. Moving it into an
/// associated const of a generic impl would defer it to monomorphization and
/// silently stop refusing anything.
///
/// The const list is emitted for every `#[model]`, so this resolves for every
/// repository over one. A repository over a hand-rolled Diesel struct fails with
/// `E0599: no associated item named __AUTUMN_CONFIDENTIAL_COLUMNS` — the same
/// class of error that struct already gets from the other `#[model]` items this
/// macro calls.
pub(super) fn confidential_column_guard(
    model_name: &Ident,
    column: &str,
    method: &str,
    clause: &str,
) -> TokenStream {
    let msg = format!(
        "`{method}` puts `{model_name}::{column}` in a server-side {clause}, but that column \
         is `#[confidential]`: it is sealed under a key the server never holds, so the \
         database only ever compares ciphertext. Declare the field \
         `#[confidential(blind_index)]` and query its companion column `{column}_bidx`, \
         whose token the client computes and the server can compare."
    );
    quote! {
        const _: () = {
            if ::autumn_web::confidential::__column_is_confidential(
                #model_name::__AUTUMN_CONFIDENTIAL_COLUMNS,
                #column,
            ) {
                ::core::panic!(#msg);
            }
        };
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn generate_derived_query_for_source(
    query: &DerivedQuery,
    table_ident: &Ident,
    model_name: &Ident,
    soft_delete: bool,
    query_source: &TokenStream,
    string_fields: &std::collections::HashSet<String>,
) -> TokenStream {
    let field_idents: Vec<Ident> = query.fields.iter().map(|f| format_ident!("{f}")).collect();
    let param_names: Vec<Ident> = query.fields.iter().map(|f| format_ident!("{f}")).collect();
    let table_name_str = table_ident.to_string();

    // #1771: refuse a WHERE over a sealed column at build time.
    let method_name = format!(
        "{}_by_{}",
        query.prefix,
        query.fields.join(&format!("_{}_", query.combinator))
    );
    let confidential_guards: Vec<TokenStream> = query
        .fields
        .iter()
        .map(|f| confidential_column_guard(model_name, f, &method_name, "WHERE clause"))
        .collect();

    // Build the filter chain. For `String`-typed parameters we route the value
    // through the encrypted-column registry at runtime: a deterministic-encrypted
    // column is matched by its stable ciphertext, a randomized one errors (equality
    // is impossible), and a plain column passes through unchanged (#805). Non-string
    // params (e.g. an i64 id) can never target an encrypted column, so they filter
    // directly. The encoded value is bound to a `let` so its `?` lives in the async
    // method body rather than inside the Diesel expression.
    let mut encode_lets: Vec<TokenStream> = Vec::new();
    let filters: Vec<TokenStream> = field_idents
        .iter()
        .zip(param_names.iter())
        .map(|(field, param)| {
            if string_fields.contains(&field.to_string()) {
                let field_str = field.to_string();
                let enc_ident = format_ident!("__autumn_q_{field}");
                let norm_ident = format_ident!("__autumn_qn_{field}");
                // #1379 AC3: canonicalize the lookup argument for `#[normalize]`
                // columns so `find_by_email("  FOO@X.com ")` matches the stored
                // `foo@x.com` row. Dispatches through the autoref-specialization
                // probe, so it returns the raw value for non-normalized columns
                // and for hand-written models that don't implement
                // `NormalizedModel`. Runs *before* the encrypted-column encoder
                // (a normalized + deterministic-encrypted column matches on the
                // canonical form).
                encode_lets.push(quote! {
                    let #norm_ident = {
                        #[allow(unused_imports)]
                        use ::autumn_web::normalize::{SpezLookupNo as _, SpezLookupYes as _};
                        ::autumn_web::normalize::SpezLookup::<#model_name>(
                            ::core::marker::PhantomData, #field_str, &#param,
                        )
                        .spez_lookup()
                    };
                    let #enc_ident = ::autumn_web::encryption::encode_derived_query_param(
                        #table_name_str, #field_str, &#norm_ident,
                    )
                    .map_err(|__e| ::autumn_web::AutumnError::internal_server_error_msg(
                        __e.to_string(),
                    ))?;
                });
                quote! { .filter(#table_ident::#field.eq(&#enc_ident)) }
            } else {
                quote! { .filter(#table_ident::#field.eq(&#param)) }
            }
        })
        .collect();

    // Soft-delete repositories exclude archived rows in all derived find/count/exists queries.
    let soft_delete_filter = if soft_delete {
        quote! { .filter(#table_ident::deleted_at.is_null()) }
    } else {
        quote! {}
    };

    match query.prefix.as_str() {
        "find" => {
            quote! {
                #(#confidential_guards)*
                #(#encode_lets)*
                let mut conn = self.__autumn_acquire_read_conn().await?;
                #query_source
                    #(#filters)*
                    #soft_delete_filter
                    .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)
            }
        }
        "count" => {
            quote! {
                #(#confidential_guards)*
                #(#encode_lets)*
                let mut conn = self.__autumn_acquire_read_conn().await?;
                #query_source
                    #(#filters)*
                    #soft_delete_filter
                    .count()
                    .get_result::<i64>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)
            }
        }
        "delete" => {
            if soft_delete {
                quote! {
                    #(#confidential_guards)*
                    #(#encode_lets)*
                    // The derived soft-delete / timestamp write has no `AppState`
                    // in scope. The ambient clock follows a running `Sim` (autumn
                    // #2967), and is the system clock otherwise.
                    let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
                    let mut conn = self.__autumn_acquire_conn().await?;
                    ::autumn_web::reexports::diesel::update(
                        #query_source #(#filters)* .filter(#table_ident::deleted_at.is_null())
                    )
                    .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                    .execute(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                    Ok(())
                }
            } else {
                quote! {
                    #(#confidential_guards)*
                    #(#encode_lets)*
                    let mut conn = self.__autumn_acquire_conn().await?;
                    ::autumn_web::reexports::diesel::delete(#query_source #(#filters)*)
                        .execute(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                    Ok(())
                }
            }
        }
        "exists" => {
            quote! {
                #(#confidential_guards)*
                #(#encode_lets)*
                let mut conn = self.__autumn_acquire_read_conn().await?;
                ::autumn_web::reexports::diesel::select(
                    ::autumn_web::reexports::diesel::dsl::exists(
                        #query_source #(#filters)* #soft_delete_filter
                    )
                )
                .get_result::<bool>(&mut conn)
                .await
                .map_err(::autumn_web::AutumnError::from)
            }
        }
        _ => {
            let msg = format!(
                "Unsupported query prefix: {}. Supported prefixes are find, count, delete, exists.",
                query.prefix
            );
            quote! { ::core::compile_error!(#msg); }
        }
    }
}

pub(super) fn generate_derived_query(
    query: &DerivedQuery,
    table_ident: &Ident,
    model_name: &Ident,
    soft_delete: bool,
    tenant_scoped: bool,
    string_fields: &std::collections::HashSet<String>,
) -> TokenStream {
    if tenant_scoped {
        let across_tenants_query = generate_derived_query_for_source(
            query,
            table_ident,
            model_name,
            soft_delete,
            &quote! { #table_ident::table },
            string_fields,
        );
        let scoped_query = generate_derived_query_for_source(
            query,
            table_ident,
            model_name,
            soft_delete,
            &quote! { #table_ident::table.filter(#table_ident::tenant_id.eq(tenant_id)) },
            string_fields,
        );
        quote! {
            if self.across_tenants {
                #across_tenants_query
            } else {
                let tenant_id = match ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten() {
                    ::core::option::Option::Some(t) => t,
                    ::core::option::Option::None => {
                        return ::core::result::Result::Err(::autumn_web::AutumnError::internal_server_error_msg(
                            "no tenant context was established"
                        ));
                    }
                };
                #scoped_query
            }
        }
    } else {
        generate_derived_query_for_source(
            query,
            table_ident,
            model_name,
            soft_delete,
            &quote! { #table_ident::table },
            string_fields,
        )
    }
}

/// Whether a derived-query parameter type is a string (`String`, `&str`,
/// `&String`, …). Only string params can target an at-rest encrypted column
/// (encrypted columns are non-null `String` in v1), so only these are routed
/// through the runtime registry encoder.
pub(super) fn is_string_param_type(ty: &syn::Type) -> bool {
    match ty {
        syn::Type::Reference(r) => is_string_param_type(&r.elem),
        syn::Type::Path(p) => p
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "String" || s.ident == "str"),
        _ => false,
    }
}
