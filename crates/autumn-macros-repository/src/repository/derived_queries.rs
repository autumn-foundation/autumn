//! Emit the methods read off the annotated trait's own body.

use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use syn::{Ident, TraitItem};

use super::config::RepoConfig;
use super::derived::{
    AggKind, FindOrCreateSpec, GroupedAggregateSpec, diesel_sql_type_for, generate_derived_query,
    is_string_param_type, option_inner_type, parse_grouped_aggregate_name, parse_query_name,
    parse_vec_pair_type, pg_cast_type_for, type_is_bare_ident, type_is_option_of,
};

/// The methods and declarations read off the annotated trait's own body.
pub(super) struct DerivedQueries {
    /// `find_by_*` / `count_by_*` / `delete_by_*` trait declarations.
    pub(super) derived_trait_methods: Vec<TokenStream>,
    /// Their implementations.
    pub(super) derived_impl_methods: Vec<TokenStream>,
    /// `find_or_create_by_*` declarations, codegen'd by `emit_query_surface`.
    pub(super) find_or_create_specs: Vec<FindOrCreateSpec>,
    /// `sum_*_grouped_by_*` declarations, codegen'd by `emit_query_surface`.
    pub(super) grouped_aggregate_specs: Vec<GroupedAggregateSpec>,
    /// Per-shard helpers for the derived reads that fan out.
    pub(super) derived_one_shard_helpers: Vec<TokenStream>,
}

/// What `emit_derived_queries` needs beyond [`RepoConfig`].
pub(super) struct DerivedQueriesInputs<'a> {
    /// The trait the user wrote, whose method names are the query language.
    pub(super) trait_def: &'a syn::ItemTrait,
}

/// Read the declared method names and emit the queries they name.
///
/// This is the only slab that reads the user's trait body rather than the
/// attribute, so it moves on its own.
// The same grandfathered allows `repository_macro` carries: this body was
// lifted out of it verbatim, so the lint surface moved with the code.
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_derived_queries(
    config: &RepoConfig,
    inputs: &DerivedQueriesInputs<'_>,
) -> DerivedQueries {
    let DerivedQueriesInputs { trait_def } = *inputs;

    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let new_name = format_ident!("New{model_name}");

    // Parse derived query methods from trait body
    let mut derived_trait_methods = Vec::new();
    let mut derived_impl_methods = Vec::new();
    // §1382: race-safe `find_or_create_by_*` declarations. Collected here and
    // codegen'd near the batch-feature bindings (once `tenant_query_filter`
    // is in scope), then spliced into the inherent `impl Pg*` block.
    let mut find_or_create_specs: Vec<FindOrCreateSpec> = Vec::new();
    // §1364: typed grouped aggregate declarations. Collected here and codegen'd
    // near the batch-feature bindings (once `tenant_query_filter` is in scope),
    // then spliced into the inherent `impl Pg*` block as lazy builder methods.
    let mut grouped_aggregate_specs: Vec<GroupedAggregateSpec> = Vec::new();
    // §1d: per-shard helpers for derived read methods that fan out under
    // across_tenants. Emitted into the inherent impl (a trait impl cannot hold
    // non-trait members), so kept in a separate list.
    let mut derived_one_shard_helpers = Vec::new();

    // §1d: cross-shard reject for derived *write* methods (delete_by_*). Writes
    // cannot be fanned out (no cross-shard transaction), so reject under
    // across_tenants on a sharded repo instead of silently hitting one shard.
    // Empty (zero-cost) unless sharded.
    let derived_cross_shard_write_guard = if config.sharded && config.tenant_scoped {
        quote! {
            if self.across_tenants && self.__autumn_shards.is_some() {
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::bad_request_msg(
                        "cross-shard derived writes are not supported: across_tenants() cannot be \
                         used for mutation on a sharded repository"
                    )
                );
            }
        }
    } else {
        quote! {}
    };

    for item in &trait_def.items {
        if let TraitItem::Fn(method) = item {
            let method_name = method.sig.ident.to_string();

            // §1364: `<agg>_[<col>_]grouped_by_<group_col>`. Parsed and
            // codegen'd separately as an inherent method returning a lazy
            // `GroupedAggregate<'_, K, V>` builder (like find_or_create_by, not
            // a trait finder). Intercepted before the derived-query surface so
            // `count_grouped_by_x` is never mistaken for a `count_by_` finder.
            if method_name.contains("_grouped_by_") {
                let fn_ident = method.sig.ident.clone();

                // Every grouped-aggregate method must declare its pair type as
                // the return type so the macro can bake concrete SQL types.
                let declared_pair = match &method.sig.output {
                    syn::ReturnType::Type(_, ty) => parse_vec_pair_type(ty),
                    syn::ReturnType::Default => None,
                };
                let parsed = parse_grouped_aggregate_name(&method_name);

                // Sensible fallbacks used only on the error path (so the spec is
                // still well-formed for `compile_error!` emission).
                let unit_ty: syn::Type = syn::parse_quote!(());
                let mut error: Option<String>;
                let mut key_type = unit_ty.clone();
                let mut value_type = unit_ty.clone();
                let mut key_sql_type = quote! { () };
                let mut value_sql_type = quote! { () };
                let mut agg_sql_expr = String::new();
                let mut group_col = String::new();
                let mut value_col: Option<String> = None;

                match (parsed, declared_pair) {
                    (None, _) => {
                        error = Some(format!(
                            "`{method_name}` is not a valid grouped-aggregate name: use \
                             `count_grouped_by_<group_col>` or \
                             `<sum|avg|min|max>_<num_col>_grouped_by_<group_col>`"
                        ));
                    }
                    (Some(_), None) => {
                        error = Some(format!(
                            "`{method_name}` must declare its result type as `-> Vec<(K, V)>` \
                             so the aggregate's key/value SQL types are known, e.g. \
                             `fn {method_name}() -> Vec<(i64, Option<i64>)>;`"
                        ));
                    }
                    (Some((kind, num_col, gcol)), Some((k, v))) => {
                        group_col = gcol;
                        value_col.clone_from(&num_col);
                        let value_inner = option_inner_type(&v).unwrap_or(&v).clone();

                        // Numeric-column presence must match the aggregate, and
                        // sum/min/max/avg need a numeric value type to cast to.
                        error = match (kind, &num_col) {
                            (AggKind::Count, Some(_)) => Some(format!(
                                "`{method_name}`: count takes no numeric column — use \
                                 `count_grouped_by_<group_col>`"
                            )),
                            (_, None) if !matches!(kind, AggKind::Count) => Some(format!(
                                "`{method_name}`: {kw} needs a numeric column — use \
                                 `{kw}_<num_col>_grouped_by_<group_col>`",
                                kw = kind.keyword()
                            )),
                            _ => None,
                        };

                        // Nullable group keys are unsupported (#1364 review): a
                        // `K = Option<T>` makes `key_sql_type` `Nullable<T>`, and
                        // then filter binds wrap it again into
                        // `Nullable<Nullable<T>>`, producing an opaque diesel
                        // type error. The group column must be NOT NULL.
                        if error.is_none() && option_inner_type(&k).is_some() {
                            error = Some(format!(
                                "`{method_name}`: nullable group keys are unsupported — \
                                 the group column must be NOT NULL, so declare `K` as `T`, \
                                 not `Option<T>`"
                            ));
                        }

                        // The declared value type must EXACTLY match the type the
                        // aggregate casts to (#1364 review). `count` always
                        // produces `bigint` (i64) and `avg` always produces
                        // `double precision` (f64); QueryableByName does not check
                        // column OIDs, so a mismatched width silently reinterprets
                        // the raw bytes as garbage (e.g. float bytes read as i64).
                        if error.is_none() {
                            match kind {
                                AggKind::Count if !type_is_bare_ident(&v, "i64") => {
                                    error = Some(format!(
                                        "`{method_name}`: count must declare its value type as \
                                         `i64` (it produces `COUNT(*)` → bigint); a different \
                                         width silently misreads the result, e.g. \
                                         `fn {method_name}() -> Vec<(K, i64)>;`"
                                    ));
                                }
                                AggKind::Avg if !type_is_option_of(&v, "f64") => {
                                    error = Some(format!(
                                        "`{method_name}`: avg must declare its value type as \
                                         `Option<f64>` (it always casts to double precision); a \
                                         different width silently reinterprets the float bytes as \
                                         garbage, e.g. `fn {method_name}() -> Vec<(K, Option<f64>)>;`"
                                    ));
                                }
                                AggKind::Sum | AggKind::Min | AggKind::Max
                                    if option_inner_type(&v).is_none() =>
                                {
                                    // SUM/MIN/MAX over an empty or all-NULL group
                                    // returns SQL NULL, which QueryableByName
                                    // cannot deserialize into a non-nullable
                                    // value — it would fail at runtime. Force the
                                    // declaration to be nullable (#1364 review).
                                    error = Some(format!(
                                        "`{method_name}`: {kw} must declare its value type as \
                                         `Option<T>` for a numeric `T` (it returns SQL NULL over \
                                         an empty or all-NULL group), e.g. \
                                         `fn {method_name}() -> Vec<(K, Option<T>)>;`",
                                        kw = kind.keyword()
                                    ));
                                }
                                _ => {}
                            }
                        }

                        // Build the aggregate SQL, casting so the result
                        // deserializes back into the declared value type
                        // (Postgres widens SUM/AVG).
                        if error.is_none() {
                            agg_sql_expr = match kind {
                                AggKind::Count => "COUNT(*)".to_string(),
                                AggKind::Avg => {
                                    format!(
                                        "CAST(AVG(\"{}\") AS double precision)",
                                        num_col.as_ref().unwrap()
                                    )
                                }
                                AggKind::Sum | AggKind::Min | AggKind::Max => {
                                    if let Some(pg) = pg_cast_type_for(&value_inner) {
                                        let f = match kind {
                                            AggKind::Sum => "SUM",
                                            AggKind::Min => "MIN",
                                            _ => "MAX",
                                        };
                                        format!(
                                            "CAST({f}(\"{}\") AS {pg})",
                                            num_col.as_ref().unwrap()
                                        )
                                    } else {
                                        error = Some(format!(
                                            "`{method_name}`: unsupported {kw} value type — \
                                             the value must be `Option<T>` for a numeric `T` \
                                             (i16/i32/i64/f32/f64)",
                                            kw = kind.keyword()
                                        ));
                                        String::new()
                                    }
                                }
                            };
                        }

                        // Resolve concrete diesel SQL types for key + value.
                        if error.is_none() {
                            match diesel_sql_type_for(&k) {
                                Some(st) => key_sql_type = st,
                                None => {
                                    error = Some(format!(
                                        "`{method_name}`: unsupported group-column key type `{}`",
                                        k.to_token_stream()
                                    ));
                                }
                            }
                        }
                        if error.is_none() {
                            match diesel_sql_type_for(&v) {
                                Some(st) => value_sql_type = st,
                                None => {
                                    error = Some(format!(
                                        "`{method_name}`: unsupported aggregate value type `{}`",
                                        v.to_token_stream()
                                    ));
                                }
                            }
                        }

                        key_type = k;
                        value_type = v;
                    }
                }

                grouped_aggregate_specs.push(GroupedAggregateSpec {
                    fn_ident,
                    key_type,
                    value_type,
                    key_sql_type,
                    value_sql_type,
                    agg_sql_expr,
                    group_col,
                    value_col,
                    error,
                });
                continue;
            }

            // §1382: `find_or_create_by_<field>[_and_<field>...]`. Parsed and
            // codegen'd separately from the `find_by`/`count`/… derived-query
            // surface: it is an inherent method returning `(Model, bool)`, not
            // a trait finder. `parse_query_name` never matches these names
            // (`find_or_create_by_slug` → strip `find` → `_or_create_by_slug`,
            // which is not `_by_`-prefixed), but we handle them first and
            // `continue` to keep the two paths cleanly separated.
            if let Some(rest) = method_name.strip_prefix("find_or_create_by_") {
                let fn_ident = method.sig.ident.clone();

                // Map each declared parameter name to its type.
                let param_map: Vec<(String, syn::Type)> = method
                    .sig
                    .inputs
                    .iter()
                    .filter_map(|arg| {
                        let syn::FnArg::Typed(pat_type) = arg else {
                            return None;
                        };
                        let syn::Pat::Ident(pat_ident) = pat_type.pat.as_ref() else {
                            return None;
                        };
                        Some((pat_ident.ident.to_string(), (*pat_type.ty).clone()))
                    })
                    .collect();

                // Determine the lookup fields (and reject `_or_`, which would
                // span multiple unique constraints and defeat race-safety).
                let mut error: Option<String> = if rest.is_empty() {
                    Some(format!(
                        "`{method_name}` has no lookup field: name it \
                         `find_or_create_by_<field>` (optionally `_and_<field>`)"
                    ))
                } else if rest.contains("_or_") {
                    Some(format!(
                        "`{method_name}`: find_or_create_by does not support `_or_`. \
                         Race-safety requires a single unique constraint, so only a \
                         single field or an `_and_`-composite (matching one composite \
                         unique index) is allowed."
                    ))
                } else {
                    None
                };

                let field_names: Vec<String> = if error.is_some() {
                    Vec::new()
                } else {
                    rest.split("_and_").map(String::from).collect()
                };

                let mut lookup_params: Vec<(Ident, syn::Type)> = Vec::new();
                if error.is_none() {
                    for fname in &field_names {
                        if let Some((_, ty)) = param_map.iter().find(|(n, _)| n == fname) {
                            lookup_params.push((format_ident!("{fname}"), ty.clone()));
                        } else {
                            error = Some(format!(
                                "`{method_name}`: no parameter named `{fname}` was \
                                 declared. Declare each lookup field as a parameter, \
                                 e.g. `fn {method_name}({fname}: String, new: {new_name});`"
                            ));
                            break;
                        }
                    }
                }

                let string_fields: std::collections::HashSet<String> = lookup_params
                    .iter()
                    .filter(|(_, ty)| is_string_param_type(ty))
                    .map(|(ident, _)| ident.to_string())
                    .collect();

                find_or_create_specs.push(FindOrCreateSpec {
                    fn_ident,
                    lookup_params,
                    string_fields,
                    error,
                });
                continue;
            }

            if let Some(query) = parse_query_name(&method_name) {
                let fn_ident = &method.sig.ident;

                // Use the user's actual parameter types from the trait signature.
                // The user writes: fn find_by_tag(tag: String) -> Vec<Bookmark>
                // We extract the (name: Type) pairs directly.
                let user_params: Vec<TokenStream> = method
                    .sig
                    .inputs
                    .iter()
                    .filter_map(|arg| {
                        if let syn::FnArg::Typed(pat_type) = arg {
                            let pat = &pat_type.pat;
                            let ty = &pat_type.ty;
                            Some(quote! { #pat: #ty })
                        } else {
                            None // skip `self`
                        }
                    })
                    .collect();

                // The subset of parameters whose type is a string — only these can
                // bind an at-rest encrypted column, so only these are routed through
                // the runtime registry encoder in the filter chain (#805).
                let string_fields: std::collections::HashSet<String> = method
                    .sig
                    .inputs
                    .iter()
                    .filter_map(|arg| {
                        let syn::FnArg::Typed(pat_type) = arg else {
                            return None;
                        };
                        let syn::Pat::Ident(pat_ident) = pat_type.pat.as_ref() else {
                            return None;
                        };
                        is_string_param_type(&pat_type.ty).then(|| pat_ident.ident.to_string())
                    })
                    .collect();

                // Determine return type from prefix
                let return_type = match query.prefix.as_str() {
                    "find" => quote! { Vec<#model_name> },
                    "count" => quote! { i64 },
                    "exists" => quote! { bool },
                    _ => quote! { () }, // delete + unknown
                };

                let params = &user_params;

                // Bare parameter names, for forwarding to the per-shard helper.
                let param_idents: Vec<Ident> = method
                    .sig
                    .inputs
                    .iter()
                    .filter_map(|arg| {
                        let syn::FnArg::Typed(pat_type) = arg else {
                            return None;
                        };
                        let syn::Pat::Ident(pat_ident) = pat_type.pat.as_ref() else {
                            return None;
                        };
                        Some(pat_ident.ident.clone())
                    })
                    .collect();

                // A borrowed (reference) parameter can't be cloned into an owned,
                // `'static` value for the per-shard fan-out futures (cloning a
                // `&str` yields a `&str`), so cross-shard fan-out of such a derived
                // read would not compile. Reject it instead, with guidance to use
                // an owned parameter type.
                let has_borrowed_param = method.sig.inputs.iter().any(|arg| {
                    matches!(
                        arg,
                        syn::FnArg::Typed(pat_type)
                            if matches!(pat_type.ty.as_ref(), syn::Type::Reference(_))
                    )
                });

                let body = generate_derived_query(
                    &query,
                    &table_ident,
                    model_name,
                    config.soft_delete,
                    config.tenant_scoped,
                    &string_fields,
                );

                derived_trait_methods.push(quote! {
                    fn #fn_ident(&self, #(#params),*) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<#return_type>> + Send;
                });

                // §1d: under across_tenants on a sharded repo, fan out read-prefix
                // derived methods (find/count/exists) across all shards and merge;
                // reject write-prefix ones (delete). Non-sharded repos keep the
                // plain body (zero-cost).
                let is_read_prefix = matches!(query.prefix.as_str(), "find" | "count" | "exists");
                if config.sharded && config.tenant_scoped && is_read_prefix && has_borrowed_param {
                    // Borrowed-param derived read on a sharded repo: can't fan out
                    // ('static futures need owned params), so reject cross-shard.
                    let method_name = fn_ident.to_string();
                    let msg = format!(
                        "cross-shard {method_name} is not supported: across_tenants() cannot fan \
                         out a derived query with a borrowed parameter; declare the parameter as \
                         an owned type (e.g. String) to enable fan-out, or query a specific shard"
                    );
                    // Same no-shard-set rejection the owned-param branch and the
                    // count guard emit: without a shard set, an across-tenant read
                    // would bind a NULL tenant predicate and silently return a
                    // PARTIAL single-pool result, so reject rather than fall
                    // through to `#body` (#1692, #1741).
                    let no_shard_set_msg = format!(
                        "cross-shard {fn_ident} requires a configured shard set: across_tenants() \
                         cannot fan a derived query out across shards without a shard set (the \
                         repository was built without shard context, e.g. via with_pool_untracked); \
                         build it with shard context instead"
                    );
                    derived_impl_methods.push(quote! {
                        async fn #fn_ident(&self, #(#params),*) -> ::autumn_web::AutumnResult<#return_type> {
                            use ::autumn_web::reexports::diesel::prelude::*;
                            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                            if self.across_tenants {
                                // No shard set → would fall through to a partial
                                // single-pool read; reject like the owned-param
                                // branch and the count guard (#1741).
                                if self.__autumn_shards.is_none() {
                                    return ::core::result::Result::Err(
                                        ::autumn_web::AutumnError::bad_request_msg(#no_shard_set_msg)
                                    );
                                }
                                // Shard set present, but a borrowed parameter can't
                                // fan out across shards.
                                return ::core::result::Result::Err(
                                    ::autumn_web::AutumnError::bad_request_msg(#msg)
                                );
                            }
                            #body
                        }
                    });
                } else if config.sharded && config.tenant_scoped && is_read_prefix {
                    let one_shard_ident = format_ident!("__autumn_{}_one_shard", fn_ident);
                    let merge = match query.prefix.as_str() {
                        "find" => quote! { __results.into_iter().flatten().collect() },
                        "count" => quote! { __results.into_iter().sum() },
                        // "exists"
                        _ => quote! { __results.into_iter().any(|__b| __b) },
                    };
                    derived_one_shard_helpers.push(quote! {
                        #[doc(hidden)]
                        async fn #one_shard_ident(&self, #(#params),*) -> ::autumn_web::AutumnResult<#return_type> {
                            use ::autumn_web::reexports::diesel::prelude::*;
                            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                            #body
                        }
                    });
                    let no_shard_set_msg = format!(
                        "cross-shard {fn_ident} requires a configured shard set: across_tenants() \
                         cannot fan a derived query out across shards without a shard set (the \
                         repository was built without shard context, e.g. via with_pool_untracked); \
                         build it with shard context instead"
                    );
                    derived_impl_methods.push(quote! {
                        async fn #fn_ident(&self, #(#params),*) -> ::autumn_web::AutumnResult<#return_type> {
                            use ::autumn_web::reexports::diesel::prelude::*;
                            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                            // Without a shard set, an across-tenant read would bind a NULL tenant
                            // predicate and silently return a PARTIAL result over only the current
                            // pool, so we reject rather than fall through (#1692, #1741).
                            if self.across_tenants {
                                let ::core::option::Option::Some(ref __shards) = self.__autumn_shards else {
                                    return ::core::result::Result::Err(
                                        ::autumn_web::AutumnError::bad_request_msg(#no_shard_set_msg)
                                    );
                                };
                                // Params are cloned once per shard (the fan-out closure is
                                // `Fn`); allow it for `Copy` params too (e.g. an i64 filter).
                                #[allow(clippy::clone_on_copy)]
                                let __results = __shards.fan_out_shards(|__shard| {
                                    let __sub = self.__autumn_for_shard(__shard);
                                    #(let #param_idents = ::core::clone::Clone::clone(&#param_idents);)*
                                    async move { __sub.#one_shard_ident(#(#param_idents),*).await }
                                }).await?;
                                return ::core::result::Result::Ok(#merge);
                            }
                            #body
                        }
                    });
                } else {
                    derived_impl_methods.push(quote! {
                        async fn #fn_ident(&self, #(#params),*) -> ::autumn_web::AutumnResult<#return_type> {
                            use ::autumn_web::reexports::diesel::prelude::*;
                            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                            #derived_cross_shard_write_guard
                            #body
                        }
                    });
                }
            }
        }
    }
    DerivedQueries {
        derived_trait_methods,
        derived_impl_methods,
        find_or_create_specs,
        grouped_aggregate_specs,
        derived_one_shard_helpers,
    }
}
