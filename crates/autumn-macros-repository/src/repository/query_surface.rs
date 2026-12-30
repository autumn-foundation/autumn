//! Emit the query surface of the generated repository.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

use super::config::RepoConfig;
use super::derived::{
    FindOrCreateSpec, GroupedAggregateSpec, JiffTimeKind, confidential_column_guard,
    type_is_timestamptz_key,
};
use super::history::{maybe_validate_insert, vh_insert_ts};

pub(super) struct QuerySurface {
    pub(super) pagination_trait_method: TokenStream,
    pub(super) pagination_impl_method: TokenStream,
    pub(super) list_trait_method: TokenStream,
    pub(super) list_impl_method: TokenStream,
    pub(super) list_scoped_trait_method: TokenStream,
    pub(super) list_scoped_impl_method: TokenStream,
    pub(super) cursor_page_trait_method: TokenStream,
    pub(super) cursor_page_impl_method: TokenStream,
    pub(super) batch_source_impl: TokenStream,
    pub(super) find_in_batches_methods: TokenStream,
    pub(super) grouped_aggregate_methods: TokenStream,
    pub(super) find_or_create_by_methods: TokenStream,
    pub(super) tenant_scoped_traits: TokenStream,
}

/// What `emit_query_surface` needs beyond [`RepoConfig`].
pub(super) struct QuerySurfaceInputs<'a> {
    /// The generated `Pg{Trait}` struct the inherent methods hang off.
    pub(super) pg_name: &'a Ident,
    /// The `owner = <column>` identifier, when the repository declares one.
    pub(super) owner_col_ident: Option<&'a Ident>,
    /// The soft-delete `WHERE deleted_at IS NULL` fragment, or nothing.
    pub(super) sd_filter: &'a TokenStream,
    /// Rejects an `across_tenants()` write on a sharded, tenant-scoped repo.
    pub(super) cross_shard_write_guard: &'a TokenStream,
    /// The `sum_*_grouped_by_*` declarations read off the trait.
    pub(super) grouped_aggregate_specs: &'a [GroupedAggregateSpec],
    /// The `find_or_create_by_*` declarations read off the trait.
    pub(super) find_or_create_specs: &'a [FindOrCreateSpec],
}

/// Emit the generated query surface: paging, listing, batching, aggregates
/// and race-safe get-or-insert.
///
/// These are the read and helper methods a repository gets on top of CRUD.
/// They share the tenant and soft-delete fragments and nothing else, so they
/// move together as one slab.
// The same grandfathered allows `repository_macro` carries: this body was
// lifted out of it verbatim, so the lint surface moved with the code.
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_query_surface(
    config: &RepoConfig,
    inputs: &QuerySurfaceInputs<'_>,
) -> QuerySurface {
    let QuerySurfaceInputs {
        pg_name,
        owner_col_ident,
        sd_filter,
        cross_shard_write_guard,
        grouped_aggregate_specs,
        find_or_create_specs,
    } = *inputs;

    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let new_name = format_ident!("New{model_name}");
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;

    // ── Pagination methods (`page` always; `cursor_page` when cursor_key is declared) ──
    //
    // `page` runs a COUNT(*) plus a LIMIT/OFFSET query and wraps the result in
    // `Page<Model>`. `cursor_page` uses keyset pagination on the primary key `id`,
    // always i64 per the Autumn PK convention, so the cursor is stable and needs no
    // knowledge of the model's field types. When `cursor_key = field` is declared,
    // the query also orders by that field descending as a secondary sort key; the
    // cursor payload stays the last-seen `id`, so filtering is always correct.
    let pagination_trait_method = quote! {
        /// Fetch one page of records using offset pagination.
        ///
        /// Accepts a [`::autumn_web::pagination::PageRequest`] extractor value
        /// and returns a [`::autumn_web::pagination::Page`] containing the items
        /// together with total-elements / total-pages metadata.
        fn page(&self, req: &::autumn_web::pagination::PageRequest)
            -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>>> + Send;
    };

    // §1d: cross-shard paginate guard token stream (empty when not sharded).
    let page_cross_shard_guard = if config.sharded && config.tenant_scoped {
        quote! {
            if self.across_tenants {
                if self.__autumn_shards.is_some() {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard pagination is not supported: \
                             use find_all() with across_tenants() on a \
                             sharded repository instead"
                        )
                    );
                }
            }
        }
    } else {
        quote! {}
    };

    let pagination_impl_method = if config.tenant_scoped {
        quote! {
            async fn page(
                &self,
                req: &::autumn_web::pagination::PageRequest,
            ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>> {
                #page_cross_shard_guard
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let mut conn = self.__autumn_acquire_read_conn().await?;

                let query = #table_ident::table;
                if let ::core::option::Option::Some(ref t) = tenant_id {
                    let total: i64 = query
                        .filter(#table_ident::tenant_id.eq(t))
                        #sd_filter
                        .count()
                        .get_result::<i64>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                    let items: ::std::vec::Vec<#model_name> = query
                        .filter(#table_ident::tenant_id.eq(t))
                        #sd_filter
                        .order(#table_ident::id.desc())
                        .limit(req.limit())
                        .offset(req.offset())
                        .select(#model_name::as_select())
                        .load::<#model_name>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                    ::core::result::Result::Ok(::autumn_web::pagination::Page::new(items, total, req))
                } else {
                    let total: i64 = query
                        #sd_filter
                        .count()
                        .get_result::<i64>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                    let items: ::std::vec::Vec<#model_name> = query
                        #sd_filter
                        .order(#table_ident::id.desc())
                        .limit(req.limit())
                        .offset(req.offset())
                        .select(#model_name::as_select())
                        .load::<#model_name>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                    ::core::result::Result::Ok(::autumn_web::pagination::Page::new(items, total, req))
                }
            }
        }
    } else {
        quote! {
            async fn page(
                &self,
                req: &::autumn_web::pagination::PageRequest,
            ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                let mut conn = self.__autumn_acquire_read_conn().await?;
                let total: i64 = #table_ident::table
                    #sd_filter
                    .count()
                    .get_result::<i64>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                let items: ::std::vec::Vec<#model_name> = #table_ident::table
                    #sd_filter
                    .order(#table_ident::id.desc())
                    .limit(req.limit())
                    .offset(req.offset())
                    .select(#model_name::as_select())
                    .load::<#model_name>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                ::core::result::Result::Ok(::autumn_web::pagination::Page::new(items, total, req))
            }
        }
    };

    // ── #1126: allowlisted sort/filter list method ──────────────────────
    //
    // `list()` is `page()` plus allowlisted ordering and equality filtering. The DSL
    // is typed: `#[model]` generates `__autumn_list_apply_filters` and
    // `__autumn_list_apply_order` over a boxed Diesel query, matching requested keys
    // against the model's own columns. An unknown `sort` or `filter[..]` key hits
    // the default arm and is ignored, so `?sort=id;DROP TABLE` can never reach SQL.
    // Filters apply to both the COUNT and the page query, so `total` stays consistent.
    let list_trait_method = quote! {
        /// Fetch one page of records applying **allowlisted** sort + equality
        /// filters from a [`::autumn_web::pagination::ListQuery`], with offset
        /// pagination from a [`::autumn_web::pagination::PageRequest`].
        ///
        /// Only the model's own columns are sortable, and only its non-null
        /// `String`/integer/`bool` columns are filterable. A column hidden from
        /// JSON (`#[private]`, `#[serde(skip)]`) is neither. Any other requested
        /// key is silently ignored (never interpolated into SQL). An empty or
        /// unknown `sort` falls back to primary-key-descending order.
        fn list(
            &self,
            query: &::autumn_web::pagination::ListQuery,
            req: &::autumn_web::pagination::PageRequest,
        ) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>>> + Send;
    };

    // The current tenant, or `None` under `across_tenants()`. Shared by every list
    // read, so all of them scope the same way.
    let list_tenant_setup = if config.tenant_scoped {
        quote! {
            let __tenant = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
        }
    } else {
        quote! {}
    };
    let list_impl_method = if config.tenant_scoped {
        quote! {
            async fn list(
                &self,
                query: &::autumn_web::pagination::ListQuery,
                req: &::autumn_web::pagination::PageRequest,
            ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>> {
                #page_cross_shard_guard
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                // Fallback no-ops for hand-written models; the `#[model]`-generated
                // inherent methods take precedence when present.
                #[allow(unused_imports)]
                use ::autumn_web::pagination::AutumnListable as _;
                #list_tenant_setup
                let mut conn = self.__autumn_acquire_read_conn().await?;

                let mut __count_q = #table_ident::table.into_boxed() #sd_filter;
                if let ::core::option::Option::Some(ref t) = __tenant {
                    __count_q = __count_q.filter(#table_ident::tenant_id.eq(t.clone()));
                }
                let __count_q = #model_name::__autumn_list_apply_filters(__count_q, query);
                let total: i64 = __count_q
                    .count()
                    .get_result::<i64>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;

                let mut __page_q = #table_ident::table.into_boxed() #sd_filter;
                if let ::core::option::Option::Some(ref t) = __tenant {
                    __page_q = __page_q.filter(#table_ident::tenant_id.eq(t.clone()));
                }
                let __page_q = #model_name::__autumn_list_apply_filters(__page_q, query);
                let __page_q = #model_name::__autumn_list_apply_order(__page_q, query);
                let items: ::std::vec::Vec<#model_name> = __page_q
                    .limit(req.limit())
                    .offset(req.offset())
                    .select(#model_name::as_select())
                    .load::<#model_name>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                ::core::result::Result::Ok(::autumn_web::pagination::Page::new(items, total, req))
            }
        }
    } else {
        quote! {
            async fn list(
                &self,
                query: &::autumn_web::pagination::ListQuery,
                req: &::autumn_web::pagination::PageRequest,
            ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                // Fallback no-ops for hand-written models; the `#[model]`-generated
                // inherent methods take precedence when present.
                #[allow(unused_imports)]
                use ::autumn_web::pagination::AutumnListable as _;
                let mut conn = self.__autumn_acquire_read_conn().await?;

                let __count_q = #table_ident::table.into_boxed() #sd_filter;
                let __count_q = #model_name::__autumn_list_apply_filters(__count_q, query);
                let total: i64 = __count_q
                    .count()
                    .get_result::<i64>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;

                let __page_q = #table_ident::table.into_boxed() #sd_filter;
                let __page_q = #model_name::__autumn_list_apply_filters(__page_q, query);
                let __page_q = #model_name::__autumn_list_apply_order(__page_q, query);
                let items: ::std::vec::Vec<#model_name> = __page_q
                    .limit(req.limit())
                    .offset(req.offset())
                    .select(#model_name::as_select())
                    .load::<#model_name>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                ::core::result::Result::Ok(::autumn_web::pagination::Page::new(items, total, req))
            }
        }
    };

    // ── #1841: owner-scoped list method ─────────────────────────────────
    //
    // `list_scoped(owner_id, ..)` is `list(..)` with an unconditional
    // `owner_column = owner_id` filter applied to both the COUNT and the page query
    // before the allowlisted sort/filter helpers run, so `total` and the returned
    // rows agree and neither can be widened by a request-supplied filter. Emitted
    // only when `owner =` is declared; otherwise both fragments are empty. The owner
    // filter composes with tenant scoping — both are `.filter(..)` on the boxed
    // query — so a repository that is both narrows by tenant and owner.
    let (list_scoped_trait_method, list_scoped_impl_method) = if let Some(ref owner_col) =
        owner_col_ident
    {
        let trait_method = quote! {
            /// Fetch one page of records **owned by `owner_id`** applying the same
            /// allowlisted sort + equality filters as [`list`](Self::list).
            ///
            /// The `owner_id` filter is applied to both the COUNT and the page
            /// query and cannot be overridden by a request-supplied `filter[..]`
            /// key, so an owner-scoped index/search can never return another
            /// user's rows (issue #1841). A nullable owner column never matches
            /// NULL (unowned) rows.
            fn list_scoped(
                &self,
                owner_id: i64,
                query: &::autumn_web::pagination::ListQuery,
                req: &::autumn_web::pagination::PageRequest,
            ) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>>> + Send;
        };
        // Per-query tenant filters, mirroring `list`.
        let scoped_tenant_count_filter = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(ref t) = __tenant {
                    __count_q = __count_q.filter(#table_ident::tenant_id.eq(t.clone()));
                }
            }
        } else {
            quote! {}
        };
        let scoped_tenant_page_filter = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(ref t) = __tenant {
                    __page_q = __page_q.filter(#table_ident::tenant_id.eq(t.clone()));
                }
            }
        } else {
            quote! {}
        };
        let impl_method = quote! {
            async fn list_scoped(
                &self,
                owner_id: i64,
                query: &::autumn_web::pagination::ListQuery,
                req: &::autumn_web::pagination::PageRequest,
            ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>> {
                #page_cross_shard_guard
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                #[allow(unused_imports)]
                use ::autumn_web::pagination::AutumnListable as _;
                #list_tenant_setup
                let mut conn = self.__autumn_acquire_read_conn().await?;

                let mut __count_q = #table_ident::table.into_boxed() #sd_filter;
                #scoped_tenant_count_filter
                // #1841: owner filter applied BEFORE the allowlisted helpers so a
                // request `filter[..]` can only narrow, never widen, the owner set.
                __count_q = __count_q.filter(#table_ident::#owner_col.eq(owner_id));
                let __count_q = #model_name::__autumn_list_apply_filters(__count_q, query);
                let total: i64 = __count_q
                    .count()
                    .get_result::<i64>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;

                let mut __page_q = #table_ident::table.into_boxed() #sd_filter;
                #scoped_tenant_page_filter
                __page_q = __page_q.filter(#table_ident::#owner_col.eq(owner_id));
                let __page_q = #model_name::__autumn_list_apply_filters(__page_q, query);
                let __page_q = #model_name::__autumn_list_apply_order(__page_q, query);
                let items: ::std::vec::Vec<#model_name> = __page_q
                    .limit(req.limit())
                    .offset(req.offset())
                    .select(#model_name::as_select())
                    .load::<#model_name>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                ::core::result::Result::Ok(::autumn_web::pagination::Page::new(items, total, req))
            }
        };
        (trait_method, impl_method)
    } else {
        (quote! {}, quote! {})
    };

    // ── #2185: count-free list reads ────────────────────────────────────
    //
    // `list_rows`/`list_scoped_rows` are `list`/`list_scoped` without the COUNT and
    // the offset: one LIMIT statement, so all rows come from one snapshot. They use
    // the same tenant fragment and allowlist helpers as `list`/`list_scoped`.
    let list_rows_tenant_filter = if config.tenant_scoped {
        quote! {
            let __q = if let ::core::option::Option::Some(ref t) = __tenant {
                __q.filter(#table_ident::tenant_id.eq(t.clone()))
            } else {
                __q
            };
        }
    } else {
        quote! {}
    };
    // Unlike `list`'s guard, this one also rejects when no shard set is
    // configured: the read would drop the tenant filter and return one pool's
    // rows as if they were all of them (#1741).
    let rows_cross_shard_guard = |method: &str| {
        if !(config.sharded && config.tenant_scoped) {
            return quote! {};
        }
        let no_shard_set_msg = format!(
            "cross-shard {method} requires a configured shard set: across_tenants() \
             cannot read across shards without a shard set (the repository was built \
             without shard context, e.g. via with_pool_untracked); build it with shard \
             context instead"
        );
        let unsupported_msg = format!(
            "cross-shard {method} is not supported: use find_all() with \
             across_tenants() on a sharded repository instead"
        );
        quote! {
            if self.across_tenants {
                if self.__autumn_shards.is_none() {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(#no_shard_set_msg)
                    );
                }
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::bad_request_msg(#unsupported_msg)
                );
            }
        }
    };
    let rows_read = |method: &str, owner_filter: TokenStream| {
        let cross_shard_guard = rows_cross_shard_guard(method);
        quote! {
            #cross_shard_guard
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            #[allow(unused_imports)]
            use ::autumn_web::pagination::AutumnListable as _;
            #list_tenant_setup
            let __limit = <i64 as ::core::convert::TryFrom<usize>>::try_from(limit).unwrap_or(i64::MAX);
            let mut conn = self.__autumn_acquire_read_conn().await?;
            let __q = #table_ident::table.into_boxed() #sd_filter;
            #list_rows_tenant_filter
            #owner_filter
            let __q = #model_name::__autumn_list_apply_filters(__q, query);
            let __q = #model_name::__autumn_list_apply_order(__q, query);
            __q.limit(__limit)
                .select(#model_name::as_select())
                .load::<#model_name>(&mut conn)
                .await
                .map_err(::autumn_web::AutumnError::from)
        }
    };
    let list_rows_doc = quote! {
        /// One statement reads all rows, so they come from one snapshot: a
        /// concurrent insert or delete cannot duplicate or skip a row. There
        /// is no `COUNT(*)` and no offset.
        ///
        /// Use it for a bulk read, such as an export. To detect more than
        /// `limit` rows, ask for one more row than you keep.
    };
    let unscoped_rows_read = rows_read("list_rows", quote! {});
    let list_trait_method = quote! {
        #list_trait_method

        /// Load up to `limit` records in [`list`](Self::list) order, with the
        /// same allowlisted sort, filters and scope.
        ///
        #list_rows_doc
        fn list_rows(
            &self,
            query: &::autumn_web::pagination::ListQuery,
            limit: usize,
        ) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<::std::vec::Vec<#model_name>>> + Send;
    };
    let list_impl_method = quote! {
        #list_impl_method

        async fn list_rows(
            &self,
            query: &::autumn_web::pagination::ListQuery,
            limit: usize,
        ) -> ::autumn_web::AutumnResult<::std::vec::Vec<#model_name>> {
            #unscoped_rows_read
        }
    };
    let (list_scoped_trait_method, list_scoped_impl_method) = if let Some(ref owner_col) =
        owner_col_ident
    {
        // The owner filter comes before the allowlist, so a request
        // `filter[..]` can only narrow the owner's rows.
        let scoped_rows_read = rows_read(
            "list_scoped_rows",
            quote! {
                let __q = __q.filter(#table_ident::#owner_col.eq(owner_id));
            },
        );
        (
            quote! {
                #list_scoped_trait_method

                /// Load up to `limit` records **owned by `owner_id`** in
                /// [`list_scoped`](Self::list_scoped) order, with the same
                /// allowlisted sort and filters.
                ///
                #list_rows_doc
                fn list_scoped_rows(
                    &self,
                    owner_id: i64,
                    query: &::autumn_web::pagination::ListQuery,
                    limit: usize,
                ) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<::std::vec::Vec<#model_name>>> + Send;
            },
            quote! {
                #list_scoped_impl_method

                async fn list_scoped_rows(
                    &self,
                    owner_id: i64,
                    query: &::autumn_web::pagination::ListQuery,
                    limit: usize,
                ) -> ::autumn_web::AutumnResult<::std::vec::Vec<#model_name>> {
                    #scoped_rows_read
                }
            },
        )
    } else {
        (list_scoped_trait_method, list_scoped_impl_method)
    };

    // `cursor_page` is generated only when the user declares `cursor_key = field`.
    // Two modes, depending on whether `cursor_key_type` is also declared:
    //
    // With `cursor_key_type = Type` (always correct): the cursor payload is
    //   `(Type, i64)`, and the WHERE clause advances the `(cursor_key DESC, id
    //   DESC)` sort order exactly:
    //     WHERE (cursor_key, id) < (after_k, after_id)
    //   On SQLite the payload holds the key as the database stores it
    //   (`StoredCursor`), because one key can have more than one stored form.
    //
    // Without `cursor_key_type`: the cursor payload is `id` alone and the filter is
    //   `id < after_id`. This is correct when cursor_key values are monotonically
    //   correlated with id, e.g. `created_at` on an auto-increment table. For
    //   non-monotonic data (backfills, imports) implement `cursor_page` manually.
    let tenant_query_filter = if config.tenant_scoped {
        quote! {
            if !self.across_tenants {
                let tenant_id = match ::autumn_web::__private::current_tenant_string() {
                    ::core::option::Option::Some(t) => t,
                    ::core::option::Option::None => {
                        return ::core::result::Result::Err(::autumn_web::AutumnError::internal_server_error_msg(
                            "no tenant context was established"
                        ));
                    }
                };
                query = query.filter(#table_ident::tenant_id.eq(tenant_id));
            }
        }
    } else {
        quote! {}
    };

    let (cursor_page_trait_method, cursor_page_impl_method) = if let Some(ref ck) =
        config.cursor_key
    {
        let cursor_key_ident = format_ident!("{ck}");
        // #1771: the keyset paginator both orders by this column and compares it.
        // Over randomized ciphertext the order is arbitrary and the keyset never
        // converges, so this is a build failure rather than silent nonsense.
        let cursor_confidential_guard = confidential_column_guard(
            model_name,
            ck,
            "cursor_page",
            "ORDER BY and keyset predicate",
        );
        let trait_method = quote! {
            /// Fetch one page of records using keyset (cursor) pagination.
            ///
            /// The cursor token is opaque ΓÇö encode / decode it via
            /// [`::autumn_web::pagination::CursorRequest`].  The result is a
            /// [`::autumn_web::pagination::CursorPage`] containing a
            /// `next_cursor` token for the following page.
            fn cursor_page(&self, req: &::autumn_web::pagination::CursorRequest)
                -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<::autumn_web::pagination::CursorPage<#model_name>>> + Send;
        };
        // §1d: cross-shard cursor_page guard (empty when not sharded).
        let cursor_cross_shard_guard = if config.sharded && config.tenant_scoped {
            quote! {
                if self.across_tenants {
                    if self.__autumn_shards.is_some() {
                        return ::core::result::Result::Err(
                            ::autumn_web::AutumnError::bad_request_msg(
                                "cross-shard cursor pagination is not supported: \
                                 use find_all() with across_tenants() on a \
                                 sharded repository instead"
                            )
                        );
                    }
                }
            }
        } else {
            quote! {}
        };

        let impl_method = if let Some(ref key_type) = config.cursor_key_type {
            // Full two-part keyset filter ΓÇö always correct regardless of whether
            // cursor_key and id are monotonically correlated. A `jiff` key is
            // compared through its `autumn_web::db` wrapper.
            let key_ty: syn::Type = syn::parse_quote!(#key_type);
            let after_k = JiffTimeKind::of(&key_ty).map_or_else(
                || quote! { after_k },
                |kind| {
                    let wrapper = kind.wrapper();
                    quote! { #wrapper::from(after_k) }
                },
            );
            quote! {
                async fn cursor_page(
                    &self,
                    req: &::autumn_web::pagination::CursorRequest,
                ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::CursorPage<#model_name>> {
                    #cursor_confidential_guard
                    #cursor_cross_shard_guard
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let mut query = #table_ident::table.into_boxed();
                    #tenant_query_filter
                    ::autumn_web::backend_select! {
                        pg => {},
                        sqlite => {
                            if let ::core::option::Option::Some(after) =
                                req.decode::<::autumn_web::repository::StoredCursor>()
                            {
                                query = query.filter(::autumn_web::repository::keyset_before(
                                    #table_ident::#cursor_key_ident,
                                    #table_ident::id,
                                    after.key,
                                    after.id,
                                ));
                            }
                        },
                    }
                    // On SQLite, this form is a cursor of an older release.
                    if let ::core::option::Option::Some((after_k, after_id)) =
                        req.decode::<(#key_type, i64)>()
                    {
                        // A row comparison, so an index on the two columns
                        // starts at the cursor.
                        query = query.filter(::autumn_web::repository::keyset_before(
                            #table_ident::#cursor_key_ident,
                            #table_ident::id,
                            #after_k,
                            after_id,
                        ));
                    }
                    // Apply soft-delete filter when enabled.
                    #[allow(unused_mut)]
                    let mut query = query #sd_filter;
                    let query = query
                        .order((#table_ident::#cursor_key_ident.desc(), #table_ident::id.desc()))
                        .limit(req.fetch_limit());
                    ::autumn_web::backend_select! {
                        pg => {
                            let items: ::std::vec::Vec<#model_name> = query
                                .select(#model_name::as_select())
                                .load::<#model_name>(&mut conn)
                                .await
                                .map_err(::autumn_web::AutumnError::from)?;
                            ::core::result::Result::Ok(
                                ::autumn_web::pagination::CursorPage::from_overfetched(
                                    items,
                                    req,
                                    |row| (row.#cursor_key_ident.clone(), row.id),
                                )
                            )
                        },
                        sqlite => {
                            let items = query
                                .select((#model_name::as_select(), #table_ident::#cursor_key_ident))
                                .load::<(#model_name, ::autumn_web::repository::StoredKey)>(&mut conn)
                                .await
                                .map_err(::autumn_web::AutumnError::from)?;
                            ::core::result::Result::Ok(
                                ::autumn_web::pagination::CursorPage::from_overfetched(
                                    items,
                                    req,
                                    |(row, key)| ::autumn_web::repository::StoredCursor {
                                        key: key.clone(),
                                        id: row.id,
                                    },
                                )
                                .map(|(row, _)| row)
                            )
                        },
                    }
                }
            }
        } else {
            // id-only cursor ΓÇö correct when cursor_key and id are monotonically
            // correlated (the common case for created_at + auto-increment id).
            quote! {
                async fn cursor_page(
                    &self,
                    req: &::autumn_web::pagination::CursorRequest,
                ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::CursorPage<#model_name>> {
                    #cursor_confidential_guard
                    #cursor_cross_shard_guard
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let mut query = #table_ident::table.into_boxed();
                    #tenant_query_filter
                    if let ::core::option::Option::Some(after_id) = req.decode::<i64>() {
                        query = query.filter(#table_ident::id.lt(after_id));
                    }
                    // Apply soft-delete filter when enabled.
                    #[allow(unused_mut)]
                    let mut query = query #sd_filter;
                    let items: ::std::vec::Vec<#model_name> = query
                        .order((#table_ident::#cursor_key_ident.desc(), #table_ident::id.desc()))
                        .limit(req.fetch_limit())
                        .select(#model_name::as_select())
                        .load::<#model_name>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                    ::core::result::Result::Ok(
                        ::autumn_web::pagination::CursorPage::from_overfetched(
                            items,
                            req,
                            |row| row.id,
                        )
                    )
                }
            }
        };
        (trait_method, impl_method)
    } else {
        (quote! {}, quote! {})
    };

    // ── Batched iteration (find_in_batches / find_each), #1395 ──────────────
    //
    // Generated for every repository, not gated on cursor_key: a primary-key
    // ascending keyset walk that streams the whole table in bounded-memory chunks.
    // Each batch is `WHERE id > last ORDER BY id ASC LIMIT batch_size`, with no id
    // predicate on the first batch, reusing the same soft-delete filter, tenant
    // scoping, and read-routing as `find_all`/`cursor_page`.
    //
    // The generic driver and handle types live in `autumn_web::batches`; the macro
    // emits only a thin per-repo `BatchSource` impl — the keyset query — plus two
    // inherent constructors. Sharded repos mirror `cursor_page`: cross-shard
    // `across_tenants` iteration is rejected, since shard fan-out is out of scope
    // for #1395, and a single routed shard iterates normally.
    let batch_cross_shard_guard = if config.sharded && config.tenant_scoped {
        quote! {
            // Reject on the runtime `across_tenants` flag alone — independent of
            // whether a live shard set (`__autumn_shards`) is loaded. Gating on
            // `__autumn_shards.is_some()` missed the no-shard-set case (e.g. a
            // repo built via `with_pool_untracked`, where `__autumn_shards` is
            // `None`), which slipped past the guard and silently streamed a
            // PARTIAL result over only the current pool (#1692).
            if self.across_tenants {
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::bad_request_msg(
                        "cross-shard batched iteration is not supported: \
                         across_tenants() cannot fan find_in_batches/\
                         find_each out across shards; iterate each shard \
                         separately via from_shard(...) instead"
                    )
                );
            }
        }
    } else {
        quote! {}
    };

    let batch_source_impl = quote! {
        impl ::autumn_web::batches::BatchSource for #pg_name {
            type Model = #model_name;

            async fn fetch_batch_after(
                &self,
                after_id: ::core::option::Option<i64>,
                limit: i64,
            ) -> ::autumn_web::AutumnResult<::std::vec::Vec<#model_name>> {
                #batch_cross_shard_guard
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                let mut conn = self.__autumn_acquire_read_conn().await?;
                let mut query = #table_ident::table.into_boxed();
                #tenant_query_filter
                if let ::core::option::Option::Some(after) = after_id {
                    query = query.filter(#table_ident::id.gt(after));
                }
                // Apply soft-delete filter when enabled.
                #[allow(unused_mut)]
                let mut query = query #sd_filter;
                query
                    .order(#table_ident::id.asc())
                    .limit(limit)
                    .select(#model_name::as_select())
                    .load::<#model_name>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)
            }

            fn batch_key(model: &#model_name) -> i64 {
                model.id
            }
        }
    };

    let find_in_batches_methods = quote! {
        /// Iterate the whole table in bounded-memory chunks of at most
        /// `batch_size` rows, using a primary-key keyset cursor (not
        /// `LIMIT`/`OFFSET`), so deep iteration stays flat and is stable under
        /// concurrent inserts of rows ordered after the current position.
        ///
        /// Soft-delete filtering, tenant scoping and read routing match
        /// `find_all`. Drive the returned handle with `next_batch()` in a
        /// `while let` loop; drop each chunk before requesting the next to hold
        /// at most `batch_size` models at a time.
        ///
        /// Iteration ends at the first short batch; rows inserted after that
        /// point require a new iteration. Errors are retryable: the cursor
        /// only advances on success, so calling `next_batch()` again after an
        /// `Err` retries the same batch (`Ok(None)` always means completion).
        /// A `batch_size` of `0` yields an error on every `next_batch()`.
        ///
        /// ```rust,ignore
        /// let mut batches = repo.find_in_batches(1_000);
        /// while let Some(chunk) = batches.next_batch().await? {
        ///     repo.upsert_many(&recompute(chunk)).await?;
        /// }
        /// ```
        ///
        /// (`upsert_many` is not generated on repositories with hooks
        /// configured; use per-row `update` there.)
        #[must_use]
        pub fn find_in_batches(
            &self,
            batch_size: usize,
        ) -> ::autumn_web::batches::FindInBatches<'_, Self> {
            ::autumn_web::batches::FindInBatches::new(self, batch_size)
        }

        /// Iterate the whole table one model at a time while still fetching in
        /// bounded `batch_size` chunks — a convenience over
        /// [`find_in_batches`](Self::find_in_batches).
        ///
        /// ```rust,ignore
        /// let mut each = repo.find_each(500);
        /// while let Some(row) = each.next().await? {
        ///     repo.update(row.id, &patch).await?;
        /// }
        /// ```
        #[must_use]
        pub fn find_each(
            &self,
            batch_size: usize,
        ) -> ::autumn_web::batches::FindEach<'_, Self> {
            ::autumn_web::batches::FindEach::new(self, batch_size)
        }
    };

    // ── Typed grouped aggregate queries (#1364) ─────────────────────────────
    //
    // Emitted as inherent methods on the Pg* struct, parallel to
    // `find_in_batches`/`find_or_create_by`: each returns a lazy
    // `GroupedAggregate<'_, K, V>` builder. Underneath is a parameterized
    // `diesel::sql_query` with a `QueryableByName` row whose SQL types are baked
    // from the declared `Vec<(K, V)>`, routed through the read-role helper and
    // composing the same soft-delete and tenant predicates as `count`. Filter values
    // are bound, never interpolated, and `across_tenants()` on a sharded repo is
    // rejected because sum/avg/min/max cannot merge across shards.
    let grouped_aggregate_methods = {
        // Baked literals shared by every generated method.
        let table_q = format!("\"{table_name}\"");
        let config_soft_delete = config.soft_delete;
        let config_tenant_scoped = config.tenant_scoped;
        let config_sharded = config.sharded;

        let soft_delete_cond = if config_soft_delete {
            quote! { __conds.push(::std::string::String::from("deleted_at IS NULL")); }
        } else {
            quote! {}
        };

        let (tenant_resolve, tenant_cond, tenant_bind) = if config_tenant_scoped {
            (
                quote! {
                    let __tenant: ::core::option::Option<::std::string::String> =
                        if __repo.across_tenants {
                            ::core::option::Option::None
                        } else {
                            ::core::option::Option::Some(
                                ::autumn_web::__private::current_tenant_string()
                                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg(
                                        "Query scoped to tenant, but no tenant context was established"
                                    ))?,
                            )
                        };
                },
                quote! {
                    let __tenant_n = { __n += 1; __n };
                    __conds.push(format!("(${n} IS NULL OR tenant_id = ${n})", n = __tenant_n));
                },
                quote! {
                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<
                        ::autumn_web::reexports::diesel::sql_types::Text
                    >, _>(__tenant)
                },
            )
        } else {
            (quote! {}, quote! {}, quote! {})
        };

        // Reject cross-shard aggregates whenever the repo is sharded and
        // tenant-scoped at compile time and the runtime `across_tenants` flag is
        // set, whether or not a live shard set (`__autumn_shards`) is loaded.
        // sum/avg/min/max cannot merge across shards, and an across-tenant scan with
        // no shard set — built via `with_pool_untracked`, where `__autumn_shards` is
        // `None` — would bind a NULL tenant predicate and silently return a partial
        // result over the current pool alone. Gating on `__autumn_shards.is_some()`
        // missed exactly that case, so the guard keys on the sharded config and the
        // flag (#1364).
        let cross_shard_guard = if config_sharded && config_tenant_scoped {
            quote! {
                if __repo.across_tenants {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard grouped aggregates are not supported: \
                             sum/avg/min/max cannot be merged across shards; run the \
                             aggregate per shard via from_shard(...) instead"
                        )
                    );
                }
            }
        } else {
            quote! {}
        };

        let mut __methods: Vec<TokenStream> = Vec::new();
        for spec in grouped_aggregate_specs {
            let fn_ident = &spec.fn_ident;
            if let Some(msg) = &spec.error {
                __methods.push(quote! { ::core::compile_error!(#msg); });
                continue;
            }

            let key_type = &spec.key_type;
            let value_type = &spec.value_type;
            let key_sql_type = &spec.key_sql_type;
            let value_sql_type = &spec.value_sql_type;
            let agg_expr = &spec.agg_sql_expr;
            let group_col_q = format!("\"{}\"", spec.group_col);

            // #1364 encryption correctness: grouped aggregates cannot operate on an
            // at-rest `#[encrypted(...)]` column. The stored value is ciphertext, so
            // grouping would return ciphertext keys deserialized into the declared
            // key type, and `.filter_eq(plaintext)` would bind plaintext against a
            // ciphertext column and match nothing. The `find_by` path avoids this by
            // routing string params through the registry encoder; this raw-SQL path
            // cannot. Whether a column is encrypted is known only at runtime — the
            // mode is declared on the model, which this macro cannot see — so this is
            // a runtime guard against the same registry `find_by` consults, not a
            // `compile_error!`. It rejects only genuinely encrypted columns, so
            // grouping a plain `String` is unchanged. The escape hatch is a raw query.
            // #1771: a sealed column cannot be a GROUP BY key or an aggregated
            // value, so this one is refused at build time rather than at runtime.
            let confidential_guards: Vec<TokenStream> = ::core::iter::once(&spec.group_col)
                .chain(spec.value_col.as_ref())
                .map(|col| {
                    confidential_column_guard(
                        model_name,
                        col,
                        &spec.fn_ident.to_string(),
                        "GROUP BY / aggregate",
                    )
                })
                .collect();

            let enc_guard = {
                let fn_name_str = spec.fn_ident.to_string();
                let group_col_raw = spec.group_col.as_str();
                let mut checks: Vec<TokenStream> = vec![quote! {
                    if ::autumn_web::encryption::is_encrypted_column(#table_name, #group_col_raw) {
                        return ::core::result::Result::Err(
                            ::autumn_web::AutumnError::internal_server_error_msg(
                                ::std::format!(
                                    "`{m}`: grouped aggregates are not supported on the encrypted \
                                     column `{c}` (its stored value is ciphertext; grouping/filtering \
                                     would compare or return ciphertext). Use a raw query, or group on \
                                     a non-encrypted column.",
                                    m = #fn_name_str, c = #group_col_raw,
                                )
                            )
                        );
                    }
                }];
                if let Some(value_col_raw) = spec.value_col.as_deref() {
                    checks.push(quote! {
                        if ::autumn_web::encryption::is_encrypted_column(#table_name, #value_col_raw) {
                            return ::core::result::Result::Err(
                                ::autumn_web::AutumnError::internal_server_error_msg(
                                    ::std::format!(
                                        "`{m}`: grouped aggregates are not supported on the encrypted \
                                         column `{c}` (its stored value is ciphertext; grouping/filtering \
                                         would compare or return ciphertext). Use a raw query, or group on \
                                         a non-encrypted column.",
                                        m = #fn_name_str, c = #value_col_raw,
                                    )
                                )
                            );
                        }
                    });
                }
                quote! { #(#confidential_guards)* #(#checks)* }
            };
            // #1364 timezone correctness: only a `timestamptz` (`Timestamp`)
            // bucket key gets the UTC-pinning 3-arg `date_trunc` zone argument.
            // A civil `DateTime` (`timestamp`) key keeps the plain 2-arg form
            // (deterministic field truncation, session-tz independent).
            // A `jiff` key binds and loads through its `autumn_web::db` wrapper.
            let (key_deserialize_as, key_bind_map) =
                match JiffTimeKind::of(key_type).map(JiffTimeKind::wrapper) {
                    Some(wrapper) => (
                        quote! { , deserialize_as = #wrapper },
                        quote! { .map(#wrapper::from) },
                    ),
                    None => (quote! {}, quote! {}),
                };
            let bucket_zone_arg: &str = if type_is_timestamptz_key(key_type) {
                ", 'UTC'"
            } else {
                ""
            };
            let doc = format!(
                "Grouped aggregate `{fn_ident}` → lazy `GroupedAggregate<'_, K, V>` builder (issue #1364).\n\n\
                 Chain `.order_by_aggregate_desc()`/`.limit(n)` for top-N, \
                 `.filter_eq(..)`/`.filter_range(lo, hi)` to scope before grouping, \
                 or `.bucket(DateBucket::Day)` for a time series, then `.load().await`."
            );

            __methods.push(quote! {
                #[doc = #doc]
                #[must_use]
                pub fn #fn_ident<'__agg>(
                    &'__agg self,
                ) -> ::autumn_web::aggregate::GroupedAggregate<'__agg, #key_type, #value_type> {
                    let __repo = self;
                    ::autumn_web::aggregate::GroupedAggregate::new(::std::boxed::Box::new(
                        move |__opts: ::autumn_web::aggregate::AggregateOptions<#key_type>| {
                            ::std::boxed::Box::pin(async move {
                                use ::autumn_web::reexports::diesel::prelude::*;
                                use ::autumn_web::reexports::diesel_async::RunQueryDsl;

                                #enc_guard
                                #cross_shard_guard
                                #tenant_resolve

                                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                                struct __AutumnAggRow {
                                    #[diesel(sql_type = #key_sql_type #key_deserialize_as)]
                                    agg_key: #key_type,
                                    #[diesel(sql_type = #value_sql_type)]
                                    agg_val: #value_type,
                                }

                                // Group expression: bucketed (date_trunc) or the raw
                                // column. For a `timestamptz` (`Timestamp`) key,
                                // `#bucket_zone_arg` is `, 'UTC'`, so the 3-arg
                                // `date_trunc('unit', col, 'UTC')` (Postgres 12+)
                                // truncates in UTC; the 2-arg form would truncate in
                                // the DB session `TimeZone` and drift bucket
                                // boundaries across deployments (#1364). For a
                                // civil `DateTime` key it is empty. SELECT and GROUP BY
                                // reuse this string, so the expressions always match.
                                let __group_expr: ::std::string::String = match __opts.bucket {
                                    ::core::option::Option::Some(__b) => format!(
                                        "date_trunc('{unit}', {col}{zone})",
                                        unit = __b.as_trunc_unit(),
                                        col = #group_col_q,
                                        zone = #bucket_zone_arg,
                                    ),
                                    ::core::option::Option::None => ::std::string::String::from(#group_col_q),
                                };

                                // Fixed bind layout — [tenant?], eq, range_low, range_high —
                                // all bound Nullable so an unset filter is a NULL no-op and the
                                // bind chain stays constant regardless of which filters are set.
                                let mut __conds: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                                let mut __n: i32 = 0;
                                #soft_delete_cond
                                #tenant_cond
                                // A non-nullable declared key type cannot represent a
                                // NULL group, and `Option<K>` is rejected at compile
                                // time, so exclude rows whose raw group column is
                                // NULL: `GROUP BY` would otherwise emit a NULL-key
                                // group that fails to deserialize (#1364). Guarding
                                // the raw column also drops null-timestamp rows under
                                // `.bucket()`, since date_trunc of NULL is NULL. No
                                // bind param, so `$n` numbering below is unaffected,
                                // and it is a no-op on a NOT NULL column.
                                __conds.push(format!("{col} IS NOT NULL", col = #group_col_q));
                                let __eq_n = { __n += 1; __n };
                                __conds.push(format!("(${n} IS NULL OR {col} = ${n})", n = __eq_n, col = #group_col_q));
                                let __low_n = { __n += 1; __n };
                                __conds.push(format!("(${n} IS NULL OR {col} >= ${n})", n = __low_n, col = #group_col_q));
                                let __high_n = { __n += 1; __n };
                                __conds.push(format!("(${n} IS NULL OR {col} <= ${n})", n = __high_n, col = #group_col_q));

                                let mut __sql = format!(
                                    "SELECT {ge} AS agg_key, {ae} AS agg_val FROM {tbl}",
                                    ge = __group_expr, ae = #agg_expr, tbl = #table_q,
                                );
                                __sql.push_str(" WHERE ");
                                __sql.push_str(&__conds.join(" AND "));
                                __sql.push_str(&format!(" GROUP BY {}", __group_expr));
                                match __opts.order {
                                    ::autumn_web::aggregate::AggregateOrder::Desc =>
                                        __sql.push_str(" ORDER BY agg_val DESC NULLS LAST, agg_key ASC"),
                                    ::autumn_web::aggregate::AggregateOrder::Asc =>
                                        __sql.push_str(" ORDER BY agg_val ASC NULLS LAST, agg_key ASC"),
                                    ::autumn_web::aggregate::AggregateOrder::Unordered => {}
                                }
                                if let ::core::option::Option::Some(__lim) = __opts.limit {
                                    __sql.push_str(&format!(" LIMIT {}", __lim));
                                }

                                let (__low, __high) = match __opts.range {
                                    ::core::option::Option::Some((__l, __h)) => (
                                        ::core::option::Option::Some(__l),
                                        ::core::option::Option::Some(__h),
                                    ),
                                    ::core::option::Option::None => (
                                        ::core::option::Option::None,
                                        ::core::option::Option::None,
                                    ),
                                };
                                let __eq = __opts.eq;

                                let mut __conn = __repo.__autumn_acquire_read_conn().await?;
                                let __rows: ::std::vec::Vec<__AutumnAggRow> =
                                    ::autumn_web::reexports::diesel::sql_query(__sql)
                                        #tenant_bind
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<#key_sql_type>, _>(__eq #key_bind_map)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<#key_sql_type>, _>(__low #key_bind_map)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<#key_sql_type>, _>(__high #key_bind_map)
                                        .load::<__AutumnAggRow>(&mut __conn)
                                        .await
                                        .map_err(::autumn_web::AutumnError::from)?;

                                ::core::result::Result::Ok(
                                    __rows
                                        .into_iter()
                                        .map(|__r| (__r.agg_key, __r.agg_val))
                                        .collect::<::std::vec::Vec<(#key_type, #value_type)>>(),
                                )
                            }) as ::std::pin::Pin<::std::boxed::Box<
                                dyn ::std::future::Future<
                                    Output = ::autumn_web::AutumnResult<::std::vec::Vec<(#key_type, #value_type)>>,
                                > + ::core::marker::Send + '__agg,
                            >>
                        },
                    ))
                }
            });
        }
        quote! { #(#__methods)* }
    };

    // ── Race-safe get-or-insert (find_or_create_by_*, #1382) ────────────────
    //
    // Emitted as inherent async methods on the Pg* struct, parallel to
    // `find_in_batches`. They return `(Model, bool)` and take an extra `new` insert
    // value, so they do not fit the trait finder surface. The recipe:
    //   1. Preliminary lookup on the read path (replica-eligible), honoring tenant
    //      scoping and soft-delete. Found → `(row, false)`, no hooks.
    //   2. Otherwise INSERT on the primary with `ON CONFLICT DO NOTHING`, which
    //      avoids the Postgres 23505 transaction abort entirely, so no
    //      unique-violation error escapes to a caller.
    //        - Some(row): a real insert happened → `(row, true)`, with the same
    //          before_create / after_create / commit-hook weaving as `save`.
    //        - None: a concurrent caller won the race → re-lookup on the primary
    //          for read-your-writes → `(row, false)`, no hooks.
    // Unlike `upsert_many`, this is generated even on hooked repositories.
    let foc_sd_boxed = if config.soft_delete {
        quote! { query = query.filter(#table_ident::deleted_at.is_null()); }
    } else {
        quote! {}
    };
    let foc_tenant_id_let = if config.tenant_scoped {
        quote! {
            let tenant_id = if self.across_tenants {
                ::autumn_web::__private::current_tenant_string()
            } else {
                let t = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg(
                        "Query scoped to tenant, but no tenant context was established"
                    ))?;
                ::core::option::Option::Some(t)
            };
        }
    } else {
        quote! {}
    };
    // The `ON CONFLICT DO NOTHING` insert, returning `Option<Model>` (None on a
    // conflict). `#values` is the insert value binding, `#conn` a `&mut`/owned
    // connection expression matching the diesel-async surface at the call site.
    let foc_insert_opt = |values: &TokenStream, conn: &TokenStream| -> TokenStream {
        if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(ref __t) = tenant_id {
                    ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                        .values(::autumn_web::tenancy::TenantInsertable::tenant_values(#values.clone(), __t))
                        .on_conflict_do_nothing()
                        .returning(#model_name::as_select()).get_result::<#model_name>(#conn)
                        .await
                } else {
                    ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                        .values(#values.clone())
                        .on_conflict_do_nothing()
                        .returning(#model_name::as_select()).get_result::<#model_name>(#conn)
                        .await
                }
                .optional()
                .map_err(::autumn_web::AutumnError::from)?
            }
        } else {
            quote! {
                ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                    .values(#values.clone())
                    .on_conflict_do_nothing()
                    .returning(#model_name::as_select()).get_result::<#model_name>(#conn)
                    .await
                    .optional()
                    .map_err(::autumn_web::AutumnError::from)?
            }
        }
    };
    // Version-history INSERT snippets (empty unless `versioned`). `__record` is
    // the freshly-inserted row; `conn` is the in-transaction connection.
    let foc_vh_ctx = if config.versioned {
        vh_insert_ts(
            table_name,
            "insert",
            true,
            &quote! { __record },
            None,
            &quote! { conn },
            model_name,
            config.ledgered,
        )
    } else {
        quote! {}
    };
    let foc_vh_noctx = if config.versioned {
        vh_insert_ts(
            table_name,
            "insert",
            false,
            &quote! { __record },
            None,
            &quote! { conn },
            model_name,
            config.ledgered,
        )
    } else {
        quote! {}
    };
    // Post-commit hook machinery for the commit_hooks path (mirrors `save`):
    // fires after_create, then finalizes the durable commit-hook row. Only
    // reached on the created path. Ends by returning `(record, true)`.
    let foc_commit_after_machinery = quote! {
        let __autumn_pending_heartbeat =
            ::autumn_web::__private::start_repository_commit_hook_pending_finalizer_heartbeat(
                self.pool.clone(),
                __autumn_commit_hook_id.clone(),
                __autumn_commit_hook_owner.clone(),
            );
        let __autumn_after_create = ::autumn_web::__private::catch_repository_after_hook_unwind(
            self.hooks.after_create(&mut ctx, &record)
        )
        .await;
        match __autumn_after_create {
            ::core::result::Result::Ok(::core::result::Result::Ok(())) => {}
            ::core::result::Result::Ok(::core::result::Result::Err(__autumn_error)) => {
                let __autumn_error_message = __autumn_error.message();
                ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                    &self.pool,
                    &__autumn_commit_hook_id,
                    &__autumn_commit_hook_owner,
                    __autumn_error_message,
                )
                .await;
                __autumn_pending_heartbeat.cancel();
                return ::core::result::Result::Err(
                    ::autumn_web::idempotency::__cache_committed_error_response(__autumn_error)
                );
            }
            ::core::result::Result::Err(__autumn_panic) => {
                ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                    &self.pool,
                    &__autumn_commit_hook_id,
                    &__autumn_commit_hook_owner,
                    "after_create panicked",
                )
                .await;
                __autumn_pending_heartbeat.cancel();
                if self.idempotency.is_some() {
                    return ::core::result::Result::Err(
                        ::autumn_web::idempotency::__cache_committed_error_response(
                            ::autumn_web::AutumnError::internal_server_error_msg("after_create panicked")
                        )
                    );
                }
                ::std::panic::resume_unwind(__autumn_panic);
            }
        }
        let __autumn_finalize_result = ::autumn_web::__private::finalize_repository_commit_hook_after_hook(
            &self.pool,
            &__autumn_commit_hook_id,
            &__autumn_commit_hook_owner,
            &ctx,
            &__autumn_commit_hook_record,
        )
        .await;
        __autumn_pending_heartbeat.cancel();
        match __autumn_finalize_result {
            ::core::result::Result::Ok(()) => {
                ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool);
            }
            ::core::result::Result::Err(__autumn_error) => {
                ::autumn_web::reexports::tracing::warn!(
                    hook_id = %__autumn_commit_hook_id,
                    error = %__autumn_error,
                    "failed to finalize repository create commit hook after mutation commit; failing request closed"
                );
                return ::core::result::Result::Err(
                    ::autumn_web::idempotency::__cache_committed_error_response(__autumn_error)
                );
            }
        }
        ::core::result::Result::Ok((record, true))
    };

    let find_or_create_by_methods = {
        let mut __methods: Vec<TokenStream> = Vec::new();
        for spec in find_or_create_specs {
            let fn_ident = &spec.fn_ident;
            if let Some(msg) = &spec.error {
                __methods.push(quote! { ::core::compile_error!(#msg); });
                continue;
            }

            let sig_params: Vec<TokenStream> = spec
                .lookup_params
                .iter()
                .map(|(name, ty)| quote! { #name: #ty })
                .collect();

            // #1771: a get-or-insert looks the row up first, so a sealed
            // column is refused here on the same terms as `find_by`.
            let foc_name = fn_ident.to_string();
            let confidential_guards: Vec<TokenStream> = spec
                .lookup_params
                .iter()
                .map(|(name, _)| {
                    confidential_column_guard(
                        model_name,
                        &name.to_string(),
                        &foc_name,
                        "WHERE clause",
                    )
                })
                .collect();

            // Encrypted-column encoding (string fields) + boxed-query filters,
            // matching the `find_by` derived-query surface (#805).
            let table_name_str = table_ident.to_string();
            let mut encode_lets: Vec<TokenStream> = Vec::new();
            let mut filter_assigns: Vec<TokenStream> = Vec::new();
            for (name, _ty) in &spec.lookup_params {
                let fname = name.to_string();
                if spec.string_fields.contains(&fname) {
                    let enc_ident = format_ident!("__autumn_foc_{name}");
                    let norm_ident = format_ident!("__autumn_focn_{name}");
                    // #2586: canonicalize the lookup argument on a `#[normalize]`
                    // column, the same probe the derived `find_by_*` finders use.
                    // The insert normalizes its payload, so a raw lookup would
                    // miss the row it just wrote: the next identical call would
                    // conflict on insert and then miss the re-lookup too, which
                    // surfaces as the "no matching row on re-lookup" 500 rather
                    // than the existing row. Runs before the encrypted-column
                    // encoder, matching the finder order.
                    encode_lets.push(quote! {
                        let #norm_ident = {
                            #[allow(unused_imports)]
                            use ::autumn_web::normalize::{SpezLookupNo as _, SpezLookupYes as _};
                            ::autumn_web::normalize::SpezLookup::<#model_name>(
                                ::core::marker::PhantomData, #fname, &#name,
                            )
                            .spez_lookup()
                        };
                        let #enc_ident = ::autumn_web::encryption::encode_derived_query_param(
                            #table_name_str, #fname, &#norm_ident,
                        )
                        .map_err(|__e| ::autumn_web::AutumnError::internal_server_error_msg(
                            __e.to_string(),
                        ))?;
                    });
                    filter_assigns.push(quote! {
                        query = query.filter(#table_ident::#name.eq(&#enc_ident));
                    });
                } else {
                    filter_assigns.push(quote! {
                        query = query.filter(#table_ident::#name.eq(&#name));
                    });
                }
            }

            // A boxed lookup honoring tenant scoping, the eq-filters and
            // soft-delete, returning `Option<Model>`. `#conn` is a `&mut` conn.
            let make_lookup = |conn: TokenStream| -> TokenStream {
                let filter_assigns = &filter_assigns;
                quote! {
                    {
                        let mut query = #table_ident::table.into_boxed();
                        #tenant_query_filter
                        #(#filter_assigns)*
                        #foc_sd_boxed
                        query
                            .select(#model_name::as_select())
                            .first::<#model_name>(#conn)
                            .await
                            .optional()
                            .map_err(::autumn_web::AutumnError::from)?
                    }
                }
            };

            let step1_lookup = make_lookup(quote! { &mut __rconn });
            let relookup = make_lookup(quote! { &mut conn });
            // #2586: the create half runs the model's `#[validate]` rules, but a
            // refusal must not overtake the found path. Step 1 is
            // replica-eligible, so it can miss a row the primary already has
            // (and a concurrent caller can insert one after it ran); this call
            // would then insert nothing, which is exactly the case the rules do
            // not govern. Confirm on the primary before refusing, so the answer
            // does not depend on replication lag.
            let validate_or_found = {
                let primary_lookup = make_lookup(quote! { &mut __autumn_vconn });
                let call = maybe_validate_insert(&quote! { new });
                quote! {
                    if let ::core::result::Result::Err(__autumn_invalid) = #call {
                        let mut __autumn_vconn = self.__autumn_acquire_conn().await?;
                        let __autumn_existing: ::core::option::Option<#model_name> =
                            #primary_lookup;
                        if let ::core::option::Option::Some(__autumn_row) = __autumn_existing {
                            return ::core::result::Result::Ok((__autumn_row, false));
                        }
                        return ::core::result::Result::Err(__autumn_invalid);
                    }
                }
            };
            let none_branch_msg = if config.soft_delete {
                "find_or_create_by: the insert hit a unique conflict but no matching \
                 row was found on re-lookup. Two causes are possible: (1) the lookup \
                 columns are not the ones backed by the unique constraint that fired \
                 — find_or_create_by is only race-safe when its lookup columns match \
                 a unique constraint; or (2) this is a soft_delete repository and the \
                 unique index is a plain (non-partial) index, so a soft-deleted row is \
                 still occupying the unique slot: the insert conflicts with it while \
                 the `deleted_at IS NULL` lookup cannot see it. For soft_delete \
                 repositories the unique index must be partial \
                 (`... WHERE deleted_at IS NULL`) so soft-deleted rows free the slot."
            } else {
                "find_or_create_by: the insert hit a unique conflict but no matching \
                 row was found on re-lookup. The lookup columns are likely not the \
                 ones backed by the unique constraint that fired — find_or_create_by \
                 is only race-safe when its lookup columns match a unique constraint."
            };
            let none_branch = quote! {
                let __row: ::core::option::Option<#model_name> = #relookup;
                match __row {
                    ::core::option::Option::Some(__r) => ::core::result::Result::Ok((__r, false)),
                    ::core::option::Option::None => ::core::result::Result::Err(
                        ::autumn_web::AutumnError::internal_server_error_msg(
                            #none_branch_msg
                        )
                    ),
                }
            };

            let insert_new_conn = foc_insert_opt(&quote! { new }, &quote! { &mut conn });
            let insert_input_txconn = foc_insert_opt(&quote! { input }, &quote! { conn });
            let insert_new_txconn = foc_insert_opt(&quote! { new }, &quote! { conn });

            // Step 2 varies by hook configuration (mirrors `save`).
            let step2 = if commit_hooks_enabled {
                quote! {
                    use ::autumn_web::reexports::diesel_async::AsyncConnection;
                    use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                    use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};
                    #foc_tenant_id_let
                    Self::__autumn_register_repository_commit_hooks();
                    let mut conn = self.__autumn_acquire_conn().await?;
                    let __outcome: ::core::option::Option<(#model_name, MutationContext, ::std::string::String, ::std::string::String, ::autumn_web::reexports::serde_json::Value)> =
                        ::autumn_web::__private::scoped_immediate_transaction::<::core::option::Option<(#model_name, MutationContext, ::std::string::String, ::std::string::String, ::autumn_web::reexports::serde_json::Value)>, ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                            async move {
                                let mut input = new.clone();
                                let mut ctx = MutationContext::new(MutationOp::Create);
                                let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                                    ::core::option::Option::None;
                                if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                                    ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                                    __autumn_commit_hook_discriminator =
                                        ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                                }
                                self.hooks.before_create(&mut ctx, &mut input).await?;
                                let __rec_opt: ::core::option::Option<#model_name> = #insert_input_txconn;
                                match __rec_opt {
                                    ::core::option::Option::Some(__record) => {
                                        #foc_vh_ctx
                                        let __autumn_commit_hook_record = __record.__autumn_commit_hook_to_value()?;
                                        let (__autumn_commit_hook_id, __autumn_commit_hook_owner) = ::autumn_web::__private::enqueue_repository_commit_hook_pending_on_conn(
                                            conn,
                                            Self::__autumn_repository_commit_hook_key(),
                                            "create",
                                            ctx.idempotency_key.as_deref(),
                                            __autumn_commit_hook_discriminator.as_deref(),
                                            &ctx,
                                            &__autumn_commit_hook_record,
                                        )
                                        .await?;
                                        ::core::result::Result::Ok(::core::option::Option::Some((
                                            __record, ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record,
                                        )))
                                    }
                                    ::core::option::Option::None => ::core::result::Result::Ok(::core::option::Option::None),
                                }
                            }
                            .scope_boxed()
                        })
                        .await?;
                    match __outcome {
                        ::core::option::Option::Some((record, mut ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record)) => {
                            ::core::mem::drop(conn);
                            #foc_commit_after_machinery
                        }
                        ::core::option::Option::None => { #none_branch }
                    }
                }
            } else if config.hooks_type.is_some() {
                quote! {
                    use ::autumn_web::reexports::diesel_async::AsyncConnection;
                    use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                    use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};
                    #foc_tenant_id_let
                    let mut conn = self.__autumn_acquire_conn().await?;
                    let __outcome: ::core::option::Option<(#model_name, MutationContext)> =
                        ::autumn_web::__private::scoped_immediate_transaction::<::core::option::Option<(#model_name, MutationContext)>, ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                            async move {
                                let mut input = new.clone();
                                let mut ctx = MutationContext::new(MutationOp::Create);
                                self.hooks.before_create(&mut ctx, &mut input).await?;
                                let __rec_opt: ::core::option::Option<#model_name> = #insert_input_txconn;
                                match __rec_opt {
                                    ::core::option::Option::Some(__record) => {
                                        #foc_vh_ctx
                                        ::core::result::Result::Ok(::core::option::Option::Some((__record, ctx)))
                                    }
                                    ::core::option::Option::None => ::core::result::Result::Ok(::core::option::Option::None),
                                }
                            }
                            .scope_boxed()
                        })
                        .await?;
                    match __outcome {
                        ::core::option::Option::Some((__record, mut ctx)) => {
                            ::core::mem::drop(conn);
                            self.hooks.after_create(&mut ctx, &__record).await?;
                            ::core::result::Result::Ok((__record, true))
                        }
                        ::core::option::Option::None => { #none_branch }
                    }
                }
            } else if config.versioned {
                quote! {
                    use ::autumn_web::reexports::diesel_async::AsyncConnection;
                    use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                    #foc_tenant_id_let
                    let mut conn = self.__autumn_acquire_conn().await?;
                    let __inserted: ::core::option::Option<#model_name> =
                        ::autumn_web::__private::scoped_immediate_transaction::<::core::option::Option<#model_name>, ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                            async move {
                                let __rec_opt: ::core::option::Option<#model_name> = #insert_new_txconn;
                                if let ::core::option::Option::Some(ref __record) = __rec_opt {
                                    #foc_vh_noctx
                                }
                                ::core::result::Result::Ok(__rec_opt)
                            }
                            .scope_boxed()
                        })
                        .await?;
                    match __inserted {
                        ::core::option::Option::Some(__record) => ::core::result::Result::Ok((__record, true)),
                        ::core::option::Option::None => { #none_branch }
                    }
                }
            } else {
                quote! {
                    #foc_tenant_id_let
                    let mut conn = self.__autumn_acquire_conn().await?;
                    let __inserted: ::core::option::Option<#model_name> = #insert_new_conn;
                    match __inserted {
                        ::core::option::Option::Some(__record) => ::core::result::Result::Ok((__record, true)),
                        ::core::option::Option::None => { #none_branch }
                    }
                }
            };

            __methods.push(quote! {
                /// Race-safe get-or-insert keyed on the lookup column(s).
                ///
                /// Returns `(model, created)`: `created == true` only when this
                /// call actually inserted the row. When a matching row already
                /// exists (or a concurrent caller wins the insert race), the
                /// existing row is returned with `created == false`.
                ///
                /// Only the `after_create` and `after_create_commit` (commit)
                /// hooks are guaranteed to fire **exclusively** on the created
                /// path — they run only when a row is actually inserted
                /// (`created == true`). `before_create` is different: it runs
                /// *before* the `ON CONFLICT DO NOTHING` insert, so when a
                /// concurrent caller loses the insert race the method returns
                /// `created == false` yet that caller's `before_create` has
                /// already executed — and any side effects (including DB writes
                /// made inside the transaction) still occur. Keep
                /// `before_create` side effects idempotent, or move create-only
                /// work into `after_create`; do not rely on the found-path
                /// semantics to suppress `before_create`.
                ///
                /// Race-safety relies on a unique constraint covering the lookup
                /// column(s): the insert uses `ON CONFLICT DO NOTHING`, so under
                /// concurrent callers exactly one row is created, exactly one
                /// caller observes `created == true`, and no unique-violation
                /// error is surfaced. Without such a constraint the method is
                /// NOT race-safe (concurrent callers may each insert a row).
                #[allow(clippy::let_and_return, unused_variables, clippy::used_underscore_binding)]
                pub async fn #fn_ident(
                    &self,
                    #(#sig_params,)*
                    new: &#new_name,
                ) -> ::autumn_web::AutumnResult<(#model_name, bool)> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    // Cross-shard write guard: reject a get-or-insert issued via
                    // across_tenants() on a sharded, tenant-scoped repository. The
                    // lookup+insert cannot be fanned out safely across shards, so we
                    // reject rather than silently write to a single shard while
                    // matching rows on other shards go unseen. Same guard used by
                    // save/update/delete; a no-op token on non-sharded repos.
                    #cross_shard_write_guard
                    #(#confidential_guards)*
                    #(#encode_lets)*
                    // Step 1: preliminary lookup on the read path (replica-eligible).
                    {
                        let mut __rconn = self.__autumn_acquire_read_conn().await?;
                        let __found: ::core::option::Option<#model_name> = #step1_lookup;
                        if let ::core::option::Option::Some(__row) = __found {
                            return ::core::result::Result::Ok((__row, false));
                        }
                    }
                    // #2586: the row is about to be created, so normalize and
                    // then run the model's `#[validate]` rules — the same
                    // insert-path contract `save` has. Deliberately after the
                    // lookup: a found row is returned unchanged, because this
                    // call inserts nothing.
                    #[allow(unused_imports)]
                    use ::autumn_web::normalize::{
                        SpezNormalizeNo as _, SpezNormalizeNoop as _, SpezNormalizeYes as _,
                    };
                    #[allow(unused_imports)]
                    use ::std::borrow::Borrow as _;
                    let __autumn_normalized =
                        (&&::autumn_web::normalize::SpezNormalize(new)).spez_normalize_insert();
                    let new: &#new_name = __autumn_normalized.borrow();
                    #validate_or_found
                    // Step 2: create on the primary with ON CONFLICT DO NOTHING.
                    #step2
                }
            });
        }
        quote! { #(#__methods)* }
    };

    let tenant_scoped_traits = if config.tenant_scoped {
        quote! {
            impl ::autumn_web::tenancy::HasTenantIdColumn for #table_ident::table {
                type Column = #table_ident::tenant_id;
                fn column() -> Self::Column {
                    #table_ident::tenant_id
                }
            }

            impl<'a> ::autumn_web::tenancy::TenantInsertable<'a, #table_ident::table> for #new_name {
                type Values = <::autumn_web::tenancy::TenantInsertableValuesSelector<'a, Self, #table_ident::table, { <Self as ::autumn_web::tenancy::ModelTenantIdMeta>::HAS_MANUAL_TENANT_ID }> as ::autumn_web::tenancy::GetInsertableValues>::Values;

                fn tenant_values(self, tenant_id: &'a str) -> Self::Values {
                    ::autumn_web::tenancy::GetInsertableValues::get_values(::autumn_web::tenancy::TenantInsertableValuesSelector::<'a, Self, #table_ident::table, { <Self as ::autumn_web::tenancy::ModelTenantIdMeta>::HAS_MANUAL_TENANT_ID }> {
                        inner: self,
                        tenant_id,
                        _marker: ::core::marker::PhantomData,
                    })
                }
            }

            impl<'a> ::autumn_web::tenancy::TenantInsertable<'a, #table_ident::table> for #model_name {
                type Values = <::autumn_web::tenancy::TenantInsertableValuesSelector<'a, Self, #table_ident::table, { <Self as ::autumn_web::tenancy::ModelTenantIdMeta>::HAS_MANUAL_TENANT_ID }> as ::autumn_web::tenancy::GetInsertableValues>::Values;

                fn tenant_values(self, tenant_id: &'a str) -> Self::Values {
                    ::autumn_web::tenancy::GetInsertableValues::get_values(::autumn_web::tenancy::TenantInsertableValuesSelector::<'a, Self, #table_ident::table, { <Self as ::autumn_web::tenancy::ModelTenantIdMeta>::HAS_MANUAL_TENANT_ID }> {
                        inner: self,
                        tenant_id,
                        _marker: ::core::marker::PhantomData,
                    })
                }
            }
        }
    } else {
        quote! {}
    };
    QuerySurface {
        pagination_trait_method,
        pagination_impl_method,
        list_trait_method,
        list_impl_method,
        list_scoped_trait_method,
        list_scoped_impl_method,
        cursor_page_trait_method,
        cursor_page_impl_method,
        batch_source_impl,
        find_in_batches_methods,
        grouped_aggregate_methods,
        find_or_create_by_methods,
        tenant_scoped_traits,
    }
}
