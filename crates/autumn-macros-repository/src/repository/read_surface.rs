//! Emit the read surface: finders, pagination, soft delete and search.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

use super::config::RepoConfig;
use super::crud::cc_transaction_wrap;
use super::history::vh_insert_ts;

pub(super) struct ReadSurface {
    pub(super) soft_delete_trait_methods: TokenStream,
    pub(super) soft_delete_impl_methods: TokenStream,
    pub(super) find_by_id_impl: TokenStream,
    pub(super) find_all_impl: TokenStream,
    pub(super) find_all_one_shard_helper: TokenStream,
    pub(super) find_by_id_one_shard_helper: TokenStream,
    pub(super) count_impl: TokenStream,
    pub(super) count_one_shard_helper: TokenStream,
    pub(super) exists_by_id_impl: TokenStream,
    pub(super) exists_by_id_one_shard_helper: TokenStream,
    pub(super) bulk_trait_methods: TokenStream,
    pub(super) upsert_many_impl_method: TokenStream,
    pub(super) search_trait_methods: TokenStream,
    pub(super) search_impl_methods: TokenStream,
    pub(super) search_one_shard_helpers: TokenStream,
    pub(super) search_page_scoped_trait_method: TokenStream,
    pub(super) search_page_scoped_impl_method: TokenStream,
    pub(super) upsert_set_ext_impl: TokenStream,
    pub(super) upsert_execution_ext_impl: TokenStream,
    pub(super) correlate_ext_impl: TokenStream,
    pub(super) soft_delete_one_shard_helpers: Vec<TokenStream>,
    pub(super) search_compile_check: TokenStream,
    pub(super) internal_hooks_defn: TokenStream,
}

/// What `emit_read_surface` needs beyond [`RepoConfig`].
pub(super) struct ReadSurfaceInputs<'a> {
    /// The `owner = <column>` identifier, when the repository declares one.
    pub(super) owner_col_ident: Option<&'a Ident>,
    /// The soft-delete `WHERE deleted_at IS NULL` fragment, or nothing.
    pub(super) sd_filter: &'a TokenStream,
    /// Rejects an `across_tenants()` write on a sharded, tenant-scoped repo.
    pub(super) cross_shard_write_guard: &'a TokenStream,
    /// Counter-cache: decrement the parent before a row is deleted.
    pub(super) cc_before_delete: &'a TokenStream,
    /// Counter-cache: increment the parent before a row is restored.
    pub(super) cc_before_restore: &'a TokenStream,
    /// The bulk upsert body the trait method wraps.
    pub(super) upsert_many_body: &'a TokenStream,
    /// The const that says whether this repository maintains a counter cache.
    pub(super) cc_has: &'a TokenStream,
}

/// Emit the read surface: the finders, the bulk methods, soft delete and
/// full-text search.
///
/// These are the methods that only read, plus the two write shapes that share
/// their query scaffolding (`restore`, `upsert_many`). They all fork on the
/// same soft-delete and tenant fragments, which is why they move as one slab.
// The same grandfathered allows `repository_macro` carries: this body was
// lifted out of it verbatim, so the lint surface moved with the code.
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_read_surface(
    config: &RepoConfig,
    inputs: &ReadSurfaceInputs<'_>,
) -> ReadSurface {
    let ReadSurfaceInputs {
        owner_col_ident,
        sd_filter,
        cross_shard_write_guard,
        cc_before_delete,
        cc_before_restore,
        upsert_many_body,
        cc_has,
    } = *inputs;

    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let new_name = format_ident!("New{model_name}");
    let update_name = format_ident!("Update{model_name}");
    let cc_tx_wrap =
        |ret_ty: &TokenStream, body: &TokenStream| cc_transaction_wrap(cc_has, ret_ty, body);

    // Soft-delete extra trait/impl methods: restore, purge, with_deleted, only_deleted.
    //
    // #1699: `purge` is soft-delete's hard-delete escape hatch — it issues a raw
    // `DELETE FROM` and writes no history at all. On a `ledgered` repository that
    // is precisely the history-bypassing write the ledger exists to prevent, so
    // the method is not declared and not implemented: calling it does not
    // compile. `delete_by_id` (which records a delete revision) and `restore`
    // remain the whole delete surface.
    let purge_trait_method = if config.ledgered {
        quote! {}
    } else {
        quote! {
            fn purge(&self, id: i64) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<()>> + Send;
        }
    };
    let soft_delete_trait_methods = if config.soft_delete {
        quote! {
            fn restore(&self, id: i64) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<()>> + Send;
            #purge_trait_method
            fn with_deleted(&self) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<Vec<#model_name>>> + Send;
            fn only_deleted(&self) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<Vec<#model_name>>> + Send;
            fn page_only_deleted(&self, req: &::autumn_web::pagination::PageRequest) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>>> + Send;
        }
    } else {
        quote! {}
    };

    // §1d: cross-shard fan-out / reject fragments for the soft-delete readers.
    // `with_deleted` / `only_deleted` are unpaginated `Vec`-returning reads, so
    // under `across_tenants()` on a sharded repo they fan out across every shard
    // and concatenate the per-shard results (via inherent one-shard helpers, the
    // same pattern as `find_all`). `page_only_deleted` is paginated and a naive
    // fan-out would produce wrong page boundaries / totals, so it rejects (like
    // `page`). All fragments are empty (zero-cost) unless sharded + tenant_scoped.
    let mut soft_delete_one_shard_helpers: Vec<proc_macro2::TokenStream> = Vec::new();
    let (with_deleted_fan_out, only_deleted_fan_out, page_only_deleted_cross_shard_guard) =
        if config.soft_delete && config.sharded && config.tenant_scoped {
            // Without a shard set, an across-tenant read would bind a NULL tenant
            // predicate and silently return a PARTIAL result over only the current
            // pool, so we reject rather than fall through (#1692, #1741).
            let with_deleted_fan_out = quote! {
                if self.across_tenants {
                    let ::core::option::Option::Some(ref __shards) = self.__autumn_shards else {
                        return ::core::result::Result::Err(
                            ::autumn_web::AutumnError::bad_request_msg(
                                "cross-shard with_deleted requires a configured shard set: \
                                 across_tenants() cannot fan with_deleted out across shards \
                                 without a shard set (the repository was built without \
                                 shard context, e.g. via with_pool_untracked); build it \
                                 with shard context instead"
                            )
                        );
                    };
                    let __vecs = __shards.fan_out_shards(|__shard| {
                        let __sub = self.__autumn_for_shard(__shard);
                        async move { __sub.__autumn_with_deleted_one_shard().await }
                    }).await?;
                    return ::core::result::Result::Ok(
                        __vecs.into_iter().flatten().collect()
                    );
                }
            };
            let only_deleted_fan_out = quote! {
                if self.across_tenants {
                    let ::core::option::Option::Some(ref __shards) = self.__autumn_shards else {
                        return ::core::result::Result::Err(
                            ::autumn_web::AutumnError::bad_request_msg(
                                "cross-shard only_deleted requires a configured shard set: \
                                 across_tenants() cannot fan only_deleted out across shards \
                                 without a shard set (the repository was built without \
                                 shard context, e.g. via with_pool_untracked); build it \
                                 with shard context instead"
                            )
                        );
                    };
                    let __vecs = __shards.fan_out_shards(|__shard| {
                        let __sub = self.__autumn_for_shard(__shard);
                        async move { __sub.__autumn_only_deleted_one_shard().await }
                    }).await?;
                    return ::core::result::Result::Ok(
                        __vecs.into_iter().flatten().collect()
                    );
                }
            };
            let page_only_deleted_cross_shard_guard = quote! {
                if self.across_tenants && self.__autumn_shards.is_some() {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard page_only_deleted is not supported: \
                             across_tenants() fans out unpaginated reads only; \
                             page a specific shard instead"
                        )
                    );
                }
            };
            // The per-shard helpers re-run the single-shard body. The
            // sub-repo built by `__autumn_for_shard` has across_tenants = true
            // and __autumn_shards = None, so its tenant_id resolves to None and
            // the body loads every (deleted) row on that shard.
            soft_delete_one_shard_helpers.push(quote! {
                #[doc(hidden)]
                async fn __autumn_with_deleted_one_shard(&self) -> ::autumn_web::AutumnResult<::std::vec::Vec<#model_name>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    #table_ident::table
                        .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)
                }

                #[doc(hidden)]
                async fn __autumn_only_deleted_one_shard(&self) -> ::autumn_web::AutumnResult<::std::vec::Vec<#model_name>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    #table_ident::table
                        .filter(#table_ident::deleted_at.is_not_null())
                        .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)
                }
            });
            (
                with_deleted_fan_out,
                only_deleted_fan_out,
                page_only_deleted_cross_shard_guard,
            )
        } else {
            (quote! {}, quote! {}, quote! {})
        };

    // #1325: `restore` and `purge` are single-statement (transaction-free) by
    // design. A counter-cached model needs the counter to move with them:
    // `restore` re-increments (guarded on the row still being soft-deleted, so
    // restoring a live row is a no-op), and `purge` decrements only when the row
    // is still live — a purge of an already-soft-deleted row must not
    // double-decrement, since the soft delete already did.
    let cc_restore_tenant_wrap = cc_tx_wrap(
        &quote! { () },
        &quote! {
            #cc_before_restore
            let query = #table_ident::table.find(id);
            let __count = if let ::core::option::Option::Some(ref t) = tenant_id {
                ::autumn_web::reexports::diesel::update(query.filter(#table_ident::tenant_id.eq(t)))
                    .set(#table_ident::deleted_at.eq(::core::option::Option::None::<::autumn_web::db::SqlDateTime>))
                    .execute(conn)
                    .await
            } else {
                ::autumn_web::reexports::diesel::update(query)
                    .set(#table_ident::deleted_at.eq(::core::option::Option::None::<::autumn_web::db::SqlDateTime>))
                    .execute(conn)
                    .await
            }
            .map_err(::autumn_web::AutumnError::from)?;
            if __count == 0 {
                return Err(::autumn_web::AutumnError::not_found_msg(
                    format!("{} with id {} not found", stringify!(#model_name), id)
                ));
            }
            Ok(())
        },
    );
    let cc_restore_plain_wrap = cc_tx_wrap(
        &quote! { () },
        &quote! {
            #cc_before_restore
            let query = #table_ident::table.find(id);
            let __count = ::autumn_web::reexports::diesel::update(query)
                .set(#table_ident::deleted_at.eq(::core::option::Option::None::<::autumn_web::db::SqlDateTime>))
                .execute(conn)
                .await
                .map_err(::autumn_web::AutumnError::from)?;
            if __count == 0 {
                return Err(::autumn_web::AutumnError::not_found_msg(
                    format!("{} with id {} not found", stringify!(#model_name), id)
                ));
            }
            Ok(())
        },
    );
    let cc_purge_tenant_wrap = cc_tx_wrap(
        &quote! { () },
        &quote! {
            #cc_before_delete
            let query = #table_ident::table.find(id);
            let __count = if let ::core::option::Option::Some(ref t) = tenant_id {
                ::autumn_web::reexports::diesel::delete(query.filter(#table_ident::tenant_id.eq(t)))
                    .execute(conn)
                    .await
            } else {
                ::autumn_web::reexports::diesel::delete(query)
                    .execute(conn)
                    .await
            }
            .map_err(::autumn_web::AutumnError::from)?;
            if __count == 0 {
                return Err(::autumn_web::AutumnError::not_found_msg(
                    format!("{} with id {} not found", stringify!(#model_name), id)
                ));
            }
            Ok(())
        },
    );
    let cc_purge_plain_wrap = cc_tx_wrap(
        &quote! { () },
        &quote! {
            #cc_before_delete
            let query = #table_ident::table.find(id);
            let __count = ::autumn_web::reexports::diesel::delete(query)
                .execute(conn)
                .await
                .map_err(::autumn_web::AutumnError::from)?;
            if __count == 0 {
                return Err(::autumn_web::AutumnError::not_found_msg(
                    format!("{} with id {} not found", stringify!(#model_name), id)
                ));
            }
            Ok(())
        },
    );

    let soft_delete_impl_methods = if config.soft_delete {
        if config.tenant_scoped {
            let tenant_id_setup = quote! {
                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
            };

            // #1699: `restore` is the one remaining write on a ledgered
            // repository's mandatory surface that would otherwise change
            // `deleted_at` without appending a revision — leaving `ledger_as_of`
            // reporting a deleted row that the table shows as live, permanently,
            // with `ledger_verify` none the wiser. The ledgered arm runs the same
            // load-lock-write-record shape `delete_by_id` uses, recording the
            // undelete as an update revision.
            let restore_impl_method = if config.ledgered {
                let vh_restore = vh_insert_ts(
                    table_name,
                    "restore",
                    false,
                    &quote! { __restored },
                    Some(&quote! { record }),
                    &quote! { conn },
                    model_name,
                    config.ledgered,
                );
                quote! {
                    async fn restore(&self, id: i64) -> ::autumn_web::AutumnResult<()> {
                        use ::autumn_web::reexports::diesel::prelude::*;
                        use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                        use ::autumn_web::reexports::diesel_async::AsyncConnection;
                        use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                        #cross_shard_write_guard
                        #tenant_id_setup
                        let mut conn = self.__autumn_acquire_conn().await?;
                        ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| async move {
                            #cc_before_restore
                            let load_query = #table_ident::table.find(id);
                            let record = if let ::core::option::Option::Some(ref t) = tenant_id {
                                ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).first::<#model_name>(conn).await
                            } else {
                                ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                            }
                            .optional()
                            .map_err(::autumn_web::AutumnError::from)?
                            .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                format!("{} with id {} not found", stringify!(#model_name), id)
                            ))?;
                            let update_query = #table_ident::table.find(id);
                            let __restored = if let ::core::option::Option::Some(ref t) = tenant_id {
                                ::autumn_web::reexports::diesel::update(update_query.filter(#table_ident::tenant_id.eq(t)))
                                    .set(#table_ident::deleted_at.eq(::core::option::Option::None::<::autumn_web::db::SqlDateTime>))
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                            } else {
                                ::autumn_web::reexports::diesel::update(update_query)
                                    .set(#table_ident::deleted_at.eq(::core::option::Option::None::<::autumn_web::db::SqlDateTime>))
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                            }
                            .optional()
                            .map_err(::autumn_web::AutumnError::from)?
                            .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                format!("{} with id {} not found", stringify!(#model_name), id)
                            ))?;
                            #vh_restore
                            Ok(())
                        }.scope_boxed())
                        .await
                    }
                }
            } else {
                quote! {
                    async fn restore(&self, id: i64) -> ::autumn_web::AutumnResult<()> {
                        use ::autumn_web::reexports::diesel::prelude::*;
                        use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                        // §1d: restore is a write; reject cross-shard across_tenants
                        // (per-shard ids are ambiguous, like delete/purge).
                        #cross_shard_write_guard
                        #tenant_id_setup
                        let mut conn = self.__autumn_acquire_conn().await?;
                        #cc_restore_tenant_wrap
                    }
                }
            };

            // #1699: see `purge_trait_method` — a ledgered repository has no
            // hard-delete method to implement.
            let purge_impl_method = if config.ledgered {
                quote! {}
            } else {
                quote! {
                    async fn purge(&self, id: i64) -> ::autumn_web::AutumnResult<()> {
                        use ::autumn_web::reexports::diesel::prelude::*;
                        use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                        // §1d: purge is a hard delete; reject cross-shard across_tenants
                        // (per-shard ids are ambiguous and could purge another tenant's row).
                        #cross_shard_write_guard
                        #tenant_id_setup
                        let mut conn = self.__autumn_acquire_conn().await?;
                        #cc_purge_tenant_wrap
                    }
                }
            };

            quote! {
                #restore_impl_method

                #purge_impl_method

                async fn with_deleted(&self) -> ::autumn_web::AutumnResult<Vec<#model_name>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    // §1d: fan out across all shards under across_tenants. The
                    // dispatch runs before acquiring a routed connection so no
                    // drop is needed (see the find_all deadlock rule).
                    #with_deleted_fan_out
                    #tenant_id_setup
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let query = #table_ident::table;
                    if let ::core::option::Option::Some(ref t) = tenant_id {
                        query.filter(#table_ident::tenant_id.eq(t))
                            .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                            .await
                    } else {
                        query
                            .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                            .await
                    }
                    .map_err(::autumn_web::AutumnError::from)
                }

                async fn only_deleted(&self) -> ::autumn_web::AutumnResult<Vec<#model_name>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    // §1d: fan out across all shards under across_tenants.
                    #only_deleted_fan_out
                    #tenant_id_setup
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let query = #table_ident::table.filter(#table_ident::deleted_at.is_not_null());
                    if let ::core::option::Option::Some(ref t) = tenant_id {
                        query.filter(#table_ident::tenant_id.eq(t))
                            .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                            .await
                    } else {
                        query
                            .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                            .await
                    }
                    .map_err(::autumn_web::AutumnError::from)
                }

                async fn page_only_deleted(
                    &self,
                    req: &::autumn_web::pagination::PageRequest,
                ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    // §1d: paginated reads cannot fan out (page/total would be
                    // wrong across shards); reject under cross-shard access.
                    #page_only_deleted_cross_shard_guard
                    #tenant_id_setup
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let query = #table_ident::table.filter(#table_ident::deleted_at.is_not_null());
                    if let ::core::option::Option::Some(ref t) = tenant_id {
                        let total: i64 = query
                            .filter(#table_ident::tenant_id.eq(t))
                            .count()
                            .get_result::<i64>(&mut conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?;
                        let items: ::std::vec::Vec<#model_name> = query
                            .filter(#table_ident::tenant_id.eq(t))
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
                            .count()
                            .get_result::<i64>(&mut conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?;
                        let items: ::std::vec::Vec<#model_name> = query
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
            // #1699: see the tenant-scoped arm — `restore` must record the
            // undelete, or the ledger permanently disagrees with the table.
            let restore_impl_method = if config.ledgered {
                let vh_restore = vh_insert_ts(
                    table_name,
                    "restore",
                    false,
                    &quote! { __restored },
                    Some(&quote! { record }),
                    &quote! { conn },
                    model_name,
                    config.ledgered,
                );
                quote! {
                    async fn restore(&self, id: i64) -> ::autumn_web::AutumnResult<()> {
                        use ::autumn_web::reexports::diesel::prelude::*;
                        use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                        use ::autumn_web::reexports::diesel_async::AsyncConnection;
                        use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                        let mut conn = self.__autumn_acquire_conn().await?;
                        ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| async move {
                            #cc_before_restore
                            let record = ::autumn_web::maybe_for_update!(#table_ident::table.find(id).select(#model_name::as_select()))
                                .first::<#model_name>(conn)
                                .await
                                .optional()
                                .map_err(::autumn_web::AutumnError::from)?
                                .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                    format!("{} with id {} not found", stringify!(#model_name), id)
                                ))?;
                            let __restored = ::autumn_web::reexports::diesel::update(#table_ident::table.find(id))
                                .set(#table_ident::deleted_at.eq(::core::option::Option::None::<::autumn_web::db::SqlDateTime>))
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                                .optional()
                                .map_err(::autumn_web::AutumnError::from)?
                                .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                    format!("{} with id {} not found", stringify!(#model_name), id)
                                ))?;
                            #vh_restore
                            Ok(())
                        }.scope_boxed())
                        .await
                    }
                }
            } else {
                quote! {
                    async fn restore(&self, id: i64) -> ::autumn_web::AutumnResult<()> {
                        use ::autumn_web::reexports::diesel::prelude::*;
                        use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                        let mut conn = self.__autumn_acquire_conn().await?;
                        #cc_restore_plain_wrap
                    }
                }
            };

            // #1699: see `purge_trait_method`.
            let purge_impl_method = if config.ledgered {
                quote! {}
            } else {
                quote! {
                    async fn purge(&self, id: i64) -> ::autumn_web::AutumnResult<()> {
                        use ::autumn_web::reexports::diesel::prelude::*;
                        use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                        let mut conn = self.__autumn_acquire_conn().await?;
                        #cc_purge_plain_wrap
                    }
                }
            };

            quote! {
                #restore_impl_method

                #purge_impl_method

                async fn with_deleted(&self) -> ::autumn_web::AutumnResult<Vec<#model_name>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let query = #table_ident::table;
                    query
                        .select(#model_name::as_select())
                        .load::<#model_name>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)
                }

                async fn only_deleted(&self) -> ::autumn_web::AutumnResult<Vec<#model_name>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let query = #table_ident::table.filter(#table_ident::deleted_at.is_not_null());
                    query
                        .select(#model_name::as_select())
                        .load::<#model_name>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)
                }

                async fn page_only_deleted(
                    &self,
                    req: &::autumn_web::pagination::PageRequest,
                ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let query = #table_ident::table.filter(#table_ident::deleted_at.is_not_null());
                    let total: i64 = query
                        .count()
                        .get_result::<i64>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                    let items: ::std::vec::Vec<#model_name> = query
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
        quote! {}
    };

    let find_by_id_impl = if config.tenant_scoped {
        quote! {
            let tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let query = #table_ident::table.find(id);
            if let ::core::option::Option::Some(ref t) = tenant_id {
                query.filter(#table_ident::tenant_id.eq(t))
                    #sd_filter
                    .select(#model_name::as_select()).first::<#model_name>(&mut conn)
                    .await
                    .optional()
                    .map_err(::autumn_web::AutumnError::from)
            } else {
                query
                    #sd_filter
                    .select(#model_name::as_select()).first::<#model_name>(&mut conn)
                    .await
                    .optional()
                    .map_err(::autumn_web::AutumnError::from)
            }
        }
    } else {
        quote! {
            #table_ident::table
                .find(id)
                #sd_filter
                .select(#model_name::as_select()).first::<#model_name>(&mut conn)
                .await
                .optional()
                .map_err(::autumn_web::AutumnError::from)
        }
    };

    let find_all_impl = if config.tenant_scoped {
        quote! {
            let tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let query = #table_ident::table;
            if let ::core::option::Option::Some(ref t) = tenant_id {
                query.filter(#table_ident::tenant_id.eq(t))
                    #sd_filter
                    .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)
            } else {
                query
                    #sd_filter
                    .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)
            }
        }
    } else {
        quote! {
            #table_ident::table
                #sd_filter
                .select(#model_name::as_select()).load::<#model_name>(&mut conn)
                .await
                .map_err(::autumn_web::AutumnError::from)
        }
    };

    // §1d: when sharded and tenant-scoped, fan `find_all` out across all shards
    // concurrently for `across_tenants()` reads, via `ShardSet::fan_out_shards`. The
    // sub-repo is built with `__autumn_for_shard`, which honors each shard's read
    // routing and the parent request context and sets `__autumn_shards = None` to
    // prevent recursion. The per-shard work runs through the inherent
    // `__autumn_find_all_one_shard` helper below rather than the trait method, so
    // `find_all`'s RPITIT future never transitively names its own opaque type —
    // which would make its `Send` auto-trait unprovable once hooks or versioning add
    // captured state to the future.
    let (find_all_impl, find_all_one_shard_helper) = if config.sharded && config.tenant_scoped {
        let base = find_all_impl;
        let dispatch = quote! {
            // Dispatch the cross-shard fan-out before acquiring any connection: no
            // routed-shard connection is held here, so a dead parent replica or an
            // exhausted parent pool cannot fail the fan-out. `__autumn_for_shard`
            // chooses each shard's own read route and fallback (§1d).
            //
            // Without a shard set — a repo built via `with_pool_untracked`, where
            // `__autumn_shards` is `None` — an across-tenant read would bind a NULL
            // tenant predicate and silently return a partial result over the current
            // pool alone, so reject rather than fall through to the single-pool
            // query, mirroring the `count` guard (#1692, #1741).
            if self.across_tenants {
                let ::core::option::Option::Some(ref __shards) = self.__autumn_shards else {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard find_all requires a configured shard set: \
                             across_tenants() cannot fan find_all out across shards \
                             without a shard set (the repository was built without \
                             shard context, e.g. via with_pool_untracked); build it \
                             with shard context instead"
                        )
                    );
                };
                let __vecs = __shards.fan_out_shards(|__shard| {
                    let __sub = self.__autumn_for_shard(__shard);
                    async move { __sub.__autumn_find_all_one_shard().await }
                }).await?;
                return ::core::result::Result::Ok(
                    __vecs.into_iter().flatten().collect()
                );
            }
            let mut conn = self.__autumn_acquire_read_conn().await?;
            #base
        };
        let helper = quote! {
            #[doc(hidden)]
            async fn __autumn_find_all_one_shard(&self) -> ::autumn_web::AutumnResult<::std::vec::Vec<#model_name>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                let mut conn = self.__autumn_acquire_read_conn().await?;
                #base
            }
        };
        (dispatch, helper)
    } else {
        (find_all_impl, quote! {})
    };

    // §1d: fan out `find_by_id` across all shards for `across_tenants()`,
    // returning the first shard that has the row (ids are unique within a
    // shard). Without this, a cross-tenant `find_by_id` would only consult the
    // originally-routed shard and report rows on other shards as missing.
    let (find_by_id_impl, find_by_id_one_shard_helper) = if config.sharded && config.tenant_scoped {
        let base = find_by_id_impl;
        let dispatch = quote! {
            // Fan out before acquiring a parent-shard connection (see find_all).
            // Without a shard set, an across-tenant read would bind a NULL tenant
            // predicate and silently return a PARTIAL result over only the current
            // pool, so we reject rather than fall through (#1692, #1741).
            if self.across_tenants {
                let ::core::option::Option::Some(ref __shards) = self.__autumn_shards else {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard find_by_id requires a configured shard set: \
                             across_tenants() cannot fan find_by_id out across shards \
                             without a shard set (the repository was built without \
                             shard context, e.g. via with_pool_untracked); build it \
                             with shard context instead"
                        )
                    );
                };
                let __found = __shards.fan_out_shards(|__shard| {
                    let __sub = self.__autumn_for_shard(__shard);
                    async move { __sub.__autumn_find_by_id_one_shard(id).await }
                }).await?;
                // Ids are unique only within a shard: with per-shard
                // sequences two shards can hold the same id, so a match on
                // more than one shard is ambiguous. Reject rather than
                // silently returning whichever shard sorts first (#1d).
                let mut __hits = __found.into_iter().flatten();
                let __first = __hits.next();
                if __hits.next().is_some() {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::internal_server_error_msg(
                            "ambiguous cross-shard find_by_id: id matched rows on \
                             multiple shards; query a specific shard instead"
                        )
                    );
                }
                return ::core::result::Result::Ok(__first);
            }
            let mut conn = self.__autumn_acquire_read_conn().await?;
            #base
        };
        let helper = quote! {
            #[doc(hidden)]
            async fn __autumn_find_by_id_one_shard(&self, id: i64) -> ::autumn_web::AutumnResult<::core::option::Option<#model_name>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                let mut conn = self.__autumn_acquire_read_conn().await?;
                #base
            }
        };
        (dispatch, helper)
    } else {
        (find_by_id_impl, quote! {})
    };

    let count_impl = if config.tenant_scoped {
        quote! {
            let tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let query = #table_ident::table;
            if let ::core::option::Option::Some(ref t) = tenant_id {
                query.filter(#table_ident::tenant_id.eq(t))
                    #sd_filter
                    .count()
                    .get_result::<i64>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)
            } else {
                query
                    #sd_filter
                    .count()
                    .get_result::<i64>(&mut conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)
            }
        }
    } else {
        quote! {
            #table_ident::table
                #sd_filter
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .map_err(::autumn_web::AutumnError::from)
        }
    };

    let (count_impl, count_one_shard_helper) = if config.sharded && config.tenant_scoped {
        let base = count_impl;
        let dispatch = quote! {
            // Fan out before acquiring a parent-shard connection (see find_all).
            // count is legitimately mergeable across shards, so with a shard set
            // present we sum per-shard counts. Without one (e.g. a repo built via
            // `with_pool_untracked`, where `__autumn_shards` is `None`), an
            // across-tenant count would bind a NULL tenant predicate and silently
            // return a PARTIAL result over only the current pool, so we reject
            // rather than fall through to the single-pool count (#1692).
            if self.across_tenants {
                let ::core::option::Option::Some(ref __shards) = self.__autumn_shards else {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard count requires a configured shard set: \
                             across_tenants() cannot fan count out across shards \
                             without a shard set (the repository was built \
                             without shard context, e.g. via \
                             with_pool_untracked); build it with shard context \
                             instead"
                        )
                    );
                };
                let __counts = __shards.fan_out_shards(|__shard| {
                    let __sub = self.__autumn_for_shard(__shard);
                    async move { __sub.__autumn_count_one_shard().await }
                }).await?;
                return ::core::result::Result::Ok(__counts.into_iter().sum());
            }
            let mut conn = self.__autumn_acquire_read_conn().await?;
            #base
        };
        let helper = quote! {
            #[doc(hidden)]
            async fn __autumn_count_one_shard(&self) -> ::autumn_web::AutumnResult<i64> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                let mut conn = self.__autumn_acquire_read_conn().await?;
                #base
            }
        };
        (dispatch, helper)
    } else {
        (count_impl, quote! {})
    };

    let exists_by_id_impl = if config.tenant_scoped {
        quote! {
            let tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let query = #table_ident::table.find(id);
            if let ::core::option::Option::Some(ref t) = tenant_id {
                ::autumn_web::reexports::diesel::select(
                    ::autumn_web::reexports::diesel::dsl::exists(
                        query.filter(#table_ident::tenant_id.eq(t)) #sd_filter
                    )
                )
                .get_result::<bool>(&mut conn)
                .await
                .map_err(::autumn_web::AutumnError::from)
            } else {
                ::autumn_web::reexports::diesel::select(
                    ::autumn_web::reexports::diesel::dsl::exists(
                        query #sd_filter
                    )
                )
                .get_result::<bool>(&mut conn)
                .await
                .map_err(::autumn_web::AutumnError::from)
            }
        }
    } else {
        quote! {
            ::autumn_web::reexports::diesel::select(
                ::autumn_web::reexports::diesel::dsl::exists(
                    #table_ident::table.find(id) #sd_filter
                )
            )
            .get_result::<bool>(&mut conn)
            .await
            .map_err(::autumn_web::AutumnError::from)
        }
    };

    let (exists_by_id_impl, exists_by_id_one_shard_helper) = if config.sharded
        && config.tenant_scoped
    {
        let base = exists_by_id_impl;
        let dispatch = quote! {
            // Fan out before acquiring a parent-shard connection (see find_all).
            // Without a shard set, an across-tenant read would bind a NULL tenant
            // predicate and silently return a PARTIAL result over only the current
            // pool, so we reject rather than fall through (#1692, #1741).
            if self.across_tenants {
                let ::core::option::Option::Some(ref __shards) = self.__autumn_shards else {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard exists_by_id requires a configured shard set: \
                             across_tenants() cannot fan exists_by_id out across shards \
                             without a shard set (the repository was built without \
                             shard context, e.g. via with_pool_untracked); build it \
                             with shard context instead"
                        )
                    );
                };
                let __results = __shards.fan_out_shards(|__shard| {
                    let __sub = self.__autumn_for_shard(__shard);
                    async move { __sub.__autumn_exists_by_id_one_shard(id).await }
                }).await?;
                return ::core::result::Result::Ok(__results.into_iter().any(|b| b));
            }
            let mut conn = self.__autumn_acquire_read_conn().await?;
            #base
        };
        let helper = quote! {
            #[doc(hidden)]
            async fn __autumn_exists_by_id_one_shard(&self, id: i64) -> ::autumn_web::AutumnResult<bool> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                let mut conn = self.__autumn_acquire_read_conn().await?;
                #base
            }
        };
        (dispatch, helper)
    } else {
        (exists_by_id_impl, quote! {})
    };

    let upsert_many_trait_method = if config.hooks_type.is_none() && !config.no_upsert_trait {
        quote! {
            fn upsert_many(&self, records: &[#model_name]) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<Vec<#model_name>>> + Send
            where
                #model_name: ::autumn_web::reexports::diesel::Insertable<#table_ident::table>;
        }
    } else {
        quote! {}
    };

    let bulk_trait_methods = quote! {
        fn save_many(&self, new: &[#new_name]) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<Vec<#model_name>>> + Send;
        fn save_many_skip_invalid(&self, new: &[#new_name]) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<(Vec<#model_name>, Vec<(usize, ::autumn_web::AutumnError)>)>> + Send;
        fn update_many(&self, ids: &[i64], changes: &#update_name) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<Vec<#model_name>>> + Send;
        /// Bulk-delete the given ids in one statement.
        ///
        /// #1740: `dependent(...)` cascade actions DO apply on this bulk path. On
        /// a repository that declares `dependent(...)`, `delete_many` runs the same
        /// destroy/delete_all/nullify/restrict cascade the single-record
        /// `delete_by_id`/`destroy` runs — restrict probes first (a typed 409 rolls
        /// the whole transaction back), then children, then the bulk parent delete,
        /// all in one transaction — so no child is orphaned. Children are cascaded
        /// per affected parent row (so `destroy` recurses into grandchildren,
        /// #1739); set-based bulk child mutations are a possible future refinement.
        /// Repositories with no dependents keep the plain bulk delete unchanged.
        fn delete_many(&self, ids: &[i64]) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<()>> + Send;
        #upsert_many_trait_method
    };

    let upsert_many_impl_method = if config.hooks_type.is_none() && !config.no_upsert_trait {
        quote! {
            async fn upsert_many(&self, records: &[#model_name]) -> ::autumn_web::AutumnResult<Vec<#model_name>>
            where
                #model_name: ::autumn_web::reexports::diesel::Insertable<#table_ident::table>
            {
                #cross_shard_write_guard
                #upsert_many_body
            }
        }
    } else {
        quote! {}
    };

    let config_soft_delete = config.soft_delete;
    let config_tenant_scoped = config.tenant_scoped;

    let second_stage_soft_delete_filter = if config_soft_delete {
        quote! {
            records_query = records_query.filter(#table_ident::deleted_at.is_null());
        }
    } else {
        quote! {}
    };

    let second_stage_tenant_filter = if config_tenant_scoped {
        quote! {
            if let ::core::option::Option::Some(ref t) = tenant_id {
                records_query = records_query.filter(#table_ident::tenant_id.eq(t.clone()));
            }
        }
    } else {
        quote! {}
    };

    let search_trait_methods = if config.searchable {
        quote! {
            fn search(&self, query: &str) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<Vec<#model_name>>> + Send;
            fn search_page(
                &self,
                query: &str,
                req: &::autumn_web::pagination::PageRequest,
            ) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>>> + Send;
        }
    } else {
        quote! {}
    };

    let search_compile_check = if config.searchable {
        quote! {
            const _: () = {
                fn assert_searchable<T: ::autumn_web::repository::AutumnSearchableModel>() {}
                let _ = assert_searchable::<#model_name>;
                if !<#model_name as ::autumn_web::repository::AutumnSearchableModel>::IS_SEARCHABLE {
                    ::core::panic!("The backing model is not marked with #[searchable] or has no searchable fields configured, but its repository has `searchable = true` enabled.");
                }
                if <#model_name as ::autumn_web::repository::AutumnSearchableModel>::SEARCH_FIELDS.is_empty() {
                    ::core::panic!("The backing model is marked with #[searchable] but has zero searchable fields configured, but its repository has `searchable = true` enabled.");
                }
            };
        }
    } else {
        quote! {}
    };

    let internal_hooks_defn = if config.generated_internal_hooks
        && let Some(hooks_ident) = config.hooks_type.as_ref()
    {
        quote! {
            #[derive(Default, Clone)]
            pub struct #hooks_ident;

            impl ::autumn_web::hooks::MutationHooks for #hooks_ident {
                type Model = #model_name;
                type NewModel = #new_name;
                type UpdateModel = #update_name;
            }
        }
    } else {
        quote! {}
    };

    let (search_impl_methods, search_one_shard_helpers) = if config.searchable {
        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
            }
        } else {
            quote! {
                let tenant_id = ::core::option::Option::None::<::std::string::String>;
            }
        };

        // #1910 SQLite FTS5 full-text search. Postgres uses tsvector ranked search
        // (`websearch_to_tsquery`/`ts_rank_cd`); SQLite has no tsvector, so the
        // `backend_select!` sqlite arm below queries an external-content FTS5 virtual
        // table (`"<table>__fts"`, tokenized with `unicode61`) that the `AddSearch`
        // migration creates and keeps in sync with triggers. The id SELECT joins that
        // FTS table to the base table, so the tenant, soft-delete, and owner
        // predicates still filter the base table exactly as the pg arm does; it
        // matches with `WHERE "<table>__fts" MATCH ?` and ranks with `ORDER BY
        // bm25("<table>__fts", <weights>)`. The per-column weights come from the
        // `#[searchable(weight=...)]` priorities (A→10, B→5, C→2, else 1), so a
        // higher-priority field sorts first: bm25 scores lower as better, and a larger
        // weight yields a more negative score. `unicode61` folds case across the full
        // Unicode range, so `äpfel` now matches `Äpfel`. This fragment builds the
        // trusted `__autumn_bm25_weights` literal list and the fail-closed
        // `__autumn_fts_match_opt` (see `sqlite_fts5_match_query`), and is spliced
        // into each sqlite arm only.
        let sqlite_fts_setup = quote! {
            // Trusted per-column bm25 weights from the developer-declared
            // SEARCH_FIELDS priorities — never request input, so spliced as SQL
            // literals rather than bound.
            let mut __autumn_bm25_weights: ::std::vec::Vec<&'static str> = ::std::vec::Vec::new();
            for (_, __autumn_weight) in <#model_name as ::autumn_web::repository::AutumnSearchableModel>::SEARCH_FIELDS {
                __autumn_bm25_weights.push(match *__autumn_weight {
                    'A' => "10.0",
                    'B' => "5.0",
                    'C' => "2.0",
                    _ => "1.0",
                });
            }
            let __autumn_bm25_weights = __autumn_bm25_weights.join(", ");
            // Fail-closed FTS5 MATCH sanitization: `None` ⇒ no usable tokens ⇒ the
            // arm yields an empty result and runs NO query (never a full scan).
            let __autumn_fts_match_opt =
                ::autumn_web::repository::sqlite_fts5_match_query(query);
        };

        // §1d: under across_tenants on a sharded repo the `Vec`-returning
        // `search` fans out across every shard and concatenates results (ranking
        // is per-shard; the merged order is the per-shard ranking concatenated).
        // The paginated `search_page` rejects, since merging ranked pages across
        // shards would produce wrong page boundaries / totals.
        let search_fan_out = if config.sharded && config.tenant_scoped {
            quote! {
                if self.across_tenants {
                    if let ::core::option::Option::Some(ref __shards) = self.__autumn_shards {
                        let __q = ::std::string::ToString::to_string(query);
                        let __vecs = __shards.fan_out_shards(|__shard| {
                            let __sub = self.__autumn_for_shard(__shard);
                            let __q = ::core::clone::Clone::clone(&__q);
                            async move { __sub.__autumn_search_one_shard(&__q).await }
                        }).await?;
                        return ::core::result::Result::Ok(
                            __vecs.into_iter().flatten().collect()
                        );
                    }
                }
            }
        } else {
            quote! {}
        };
        let search_page_cross_shard_guard = if config.sharded && config.tenant_scoped {
            quote! {
                if self.across_tenants && self.__autumn_shards.is_some() {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard search_page is not supported: \
                             across_tenants() fans out unpaginated reads only; \
                             page a specific shard instead"
                        )
                    );
                }
            }
        } else {
            quote! {}
        };

        // The single-shard `search` body, shared by the trait method (as the
        // fan-out fallthrough) and the inherent `__autumn_search_one_shard`
        // helper, so the SQL is defined exactly once.
        let search_body = quote! {
                if query.trim().is_empty() {
                    return Ok(Vec::new());
                }

                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                struct SearchId {
                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                    id: i64,
                }

                #tenant_id_setup
                let mut conn = self.__autumn_acquire_read_conn().await?;

                let ids = ::autumn_web::backend_select! {
                    pg => {{
                        let language = <#model_name as ::autumn_web::repository::AutumnSearchableModel>::SEARCH_LANGUAGE;

                        let mut sql = format!(
                            "SELECT id FROM \"{}\" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2)",
                            #table_name
                        );
                        if #config_soft_delete {
                            sql.push_str(" AND deleted_at IS NULL");
                        }
                        if let ::core::option::Option::Some(ref _t) = tenant_id {
                            sql.push_str(" AND tenant_id = $3");
                        }
                        sql.push_str(" ORDER BY ts_rank_cd(search_vector, websearch_to_tsquery($1::regconfig, $2)) DESC, id DESC");

                        if #config_tenant_scoped {
                            if let ::core::option::Option::Some(ref t) = tenant_id {
                                ::autumn_web::reexports::diesel::sql_query(sql)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                    .load::<SearchId>(&mut conn)
                                    .await?
                            } else {
                                ::autumn_web::reexports::diesel::sql_query(sql)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                    .load::<SearchId>(&mut conn)
                                    .await?
                            }
                        } else {
                            ::autumn_web::reexports::diesel::sql_query(sql)
                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                .load::<SearchId>(&mut conn)
                                .await?
                        }
                    }},
                    sqlite => {{
                        #sqlite_fts_setup

                        match __autumn_fts_match_opt {
                            // Fail-closed: no usable tokens ⇒ empty result, no query.
                            ::core::option::Option::None => ::std::vec::Vec::<SearchId>::new(),
                            ::core::option::Option::Some(__autumn_match) => {
                                let mut sql = ::std::format!(
                                    "SELECT \"{tbl}\".id FROM \"{tbl}\" JOIN \"{tbl}__fts\" ON \"{tbl}__fts\".rowid = \"{tbl}\".id WHERE \"{tbl}__fts\" MATCH $1",
                                    tbl = #table_name
                                );
                                if #config_soft_delete {
                                    sql.push_str(&::std::format!(" AND \"{tbl}\".deleted_at IS NULL", tbl = #table_name));
                                }
                                if let ::core::option::Option::Some(ref _t) = tenant_id {
                                    sql.push_str(&::std::format!(" AND \"{tbl}\".tenant_id = $2", tbl = #table_name));
                                }
                                sql.push_str(&::std::format!(
                                    " ORDER BY bm25(\"{tbl}__fts\", {weights}), \"{tbl}\".id DESC",
                                    tbl = #table_name, weights = __autumn_bm25_weights
                                ));

                                if #config_tenant_scoped {
                                    if let ::core::option::Option::Some(ref t) = tenant_id {
                                        ::autumn_web::reexports::diesel::sql_query(sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                            .load::<SearchId>(&mut conn)
                                            .await?
                                    } else {
                                        ::autumn_web::reexports::diesel::sql_query(sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                            .load::<SearchId>(&mut conn)
                                            .await?
                                    }
                                } else {
                                    ::autumn_web::reexports::diesel::sql_query(sql)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                        .load::<SearchId>(&mut conn)
                                        .await?
                                }
                            }
                        }
                    }},
                };

                let id_list: Vec<i64> = ids.into_iter().map(|s| s.id).collect();
                if id_list.is_empty() {
                    return Ok(Vec::new());
                }

                let mut records_query = #table_ident::table
                    .filter(#table_ident::id.eq_any(&id_list))
                    .into_boxed();
                #second_stage_soft_delete_filter
                #second_stage_tenant_filter
                let records = records_query
                    .select(#model_name::as_select())
                    .load::<#model_name>(&mut conn)
                    .await?;

                let mut record_map: ::std::collections::HashMap<i64, #model_name> = records
                    .into_iter()
                    .map(|r| (r.id, r))
                    .collect();

                let sorted_records: Vec<#model_name> = id_list
                    .iter()
                    .filter_map(|id| record_map.remove(id))
                    .collect();

                Ok(sorted_records)
        };

        // The inherent per-shard helper for `search`, emitted into the inherent
        // impl block (a trait impl cannot hold non-trait methods).
        let search_one_shard_helpers = if config.sharded && config.tenant_scoped {
            quote! {
                #[doc(hidden)]
                async fn __autumn_search_one_shard(&self, query: &str) -> ::autumn_web::AutumnResult<::std::vec::Vec<#model_name>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    #search_body
                }
            }
        } else {
            quote! {}
        };

        let search_methods = quote! {
            async fn search(&self, query: &str) -> ::autumn_web::AutumnResult<Vec<#model_name>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                // §1d: fan out across all shards under across_tenants.
                #search_fan_out
                #search_body
            }

            async fn search_page(
                &self,
                query: &str,
                req: &::autumn_web::pagination::PageRequest,
            ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                // §1d: paginated search cannot fan out; reject cross-shard.
                #search_page_cross_shard_guard

                if query.trim().is_empty() {
                    return Ok(::autumn_web::pagination::Page::new(Vec::new(), 0, req));
                }

                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                struct SearchId {
                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                    id: i64,
                }

                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                struct SearchCount {
                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                    count: i64,
                }

                #tenant_id_setup
                let mut conn = self.__autumn_acquire_read_conn().await?;
                let limit = req.limit();
                let offset = req.offset();

                let (total, ids) = ::autumn_web::backend_select! {
                    pg => {{
                        // The page carries the match total as COUNT(*) OVER (), so the
                        // match set is read once. `OFFSET 0` keeps the subquery from
                        // being pulled up: the window then holds only (id, score) and the
                        // sort stays a top-N heapsort. A page past the end has no row to
                        // carry the total, so it falls back to a COUNT; an empty first
                        // page means no match at all.
                        #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                        struct SearchPageRow {
                            #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                            id: i64,
                            #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                            total: i64,
                        }

                        let language = <#model_name as ::autumn_web::repository::AutumnSearchableModel>::SEARCH_LANGUAGE;
                        let rows: ::std::vec::Vec<SearchPageRow> = {
                            let mut select_sql = format!(
                                "SELECT id, COUNT(*) OVER ()::bigint AS total FROM (SELECT id, ts_rank_cd(search_vector, websearch_to_tsquery($1::regconfig, $2)) AS score FROM \"{}\" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2)",
                                #table_name
                            );
                            if #config_soft_delete {
                                select_sql.push_str(" AND deleted_at IS NULL");
                            }
                            if let ::core::option::Option::Some(ref _t) = tenant_id {
                                select_sql.push_str(" AND tenant_id = $3");
                                select_sql.push_str(" OFFSET 0) AS hits ORDER BY score DESC, id DESC");
                                select_sql.push_str(" LIMIT $4 OFFSET $5");
                            } else {
                                select_sql.push_str(" OFFSET 0) AS hits ORDER BY score DESC, id DESC");
                                select_sql.push_str(" LIMIT $3 OFFSET $4");
                            }

                            if #config_tenant_scoped {
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::reexports::diesel::sql_query(select_sql)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                        .load::<SearchPageRow>(&mut conn)
                                        .await?
                                } else {
                                    ::autumn_web::reexports::diesel::sql_query(select_sql)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                        .load::<SearchPageRow>(&mut conn)
                                        .await?
                                }
                            } else {
                                ::autumn_web::reexports::diesel::sql_query(select_sql)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                    .load::<SearchPageRow>(&mut conn)
                                    .await?
                            }
                        };
                        let total = match rows.first() {
                            ::core::option::Option::Some(row) => row.total,
                            ::core::option::Option::None if offset == 0 => 0,
                            ::core::option::Option::None => {
                                let mut count_sql = format!(
                                    "SELECT COUNT(*) AS count FROM \"{}\" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2)",
                                    #table_name
                                );
                                if #config_soft_delete {
                                    count_sql.push_str(" AND deleted_at IS NULL");
                                }
                                if let ::core::option::Option::Some(ref _t) = tenant_id {
                                    count_sql.push_str(" AND tenant_id = $3");
                                }

                                if #config_tenant_scoped {
                                    if let ::core::option::Option::Some(ref t) = tenant_id {
                                        ::autumn_web::reexports::diesel::sql_query(count_sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                            .get_result::<SearchCount>(&mut conn)
                                            .await?
                                            .count
                                    } else {
                                        ::autumn_web::reexports::diesel::sql_query(count_sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                            .get_result::<SearchCount>(&mut conn)
                                            .await?
                                            .count
                                    }
                                } else {
                                    ::autumn_web::reexports::diesel::sql_query(count_sql)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                        .get_result::<SearchCount>(&mut conn)
                                        .await?
                                        .count
                                }
                            }
                        };
                        let ids: ::std::vec::Vec<SearchId> =
                            rows.into_iter().map(|row| SearchId { id: row.id }).collect();
                        (total, ids)
                    }},
                    sqlite => {{
                        let total = {
                            #sqlite_fts_setup
                            match __autumn_fts_match_opt {
                                // Fail-closed: no usable tokens ⇒ zero total, no query.
                                ::core::option::Option::None => 0_i64,
                                ::core::option::Option::Some(__autumn_match) => {
                                    let mut count_sql = ::std::format!(
                                        "SELECT COUNT(*) AS count FROM \"{tbl}\" JOIN \"{tbl}__fts\" ON \"{tbl}__fts\".rowid = \"{tbl}\".id WHERE \"{tbl}__fts\" MATCH $1",
                                        tbl = #table_name
                                    );
                                    if #config_soft_delete {
                                        count_sql.push_str(&::std::format!(" AND \"{tbl}\".deleted_at IS NULL", tbl = #table_name));
                                    }
                                    if let ::core::option::Option::Some(ref _t) = tenant_id {
                                        count_sql.push_str(&::std::format!(" AND \"{tbl}\".tenant_id = $2", tbl = #table_name));
                                    }

                                    if #config_tenant_scoped {
                                        if let ::core::option::Option::Some(ref t) = tenant_id {
                                            ::autumn_web::reexports::diesel::sql_query(count_sql)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                                .get_result::<SearchCount>(&mut conn)
                                                .await?
                                                .count
                                        } else {
                                            ::autumn_web::reexports::diesel::sql_query(count_sql)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                                .get_result::<SearchCount>(&mut conn)
                                                .await?
                                                .count
                                        }
                                    } else {
                                        ::autumn_web::reexports::diesel::sql_query(count_sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                            .get_result::<SearchCount>(&mut conn)
                                            .await?
                                            .count
                                    }
                                }
                            }
                        };
                        let ids = {
                            #sqlite_fts_setup
                            match __autumn_fts_match_opt {
                                // Fail-closed: no usable tokens ⇒ empty page, no query.
                                ::core::option::Option::None => ::std::vec::Vec::<SearchId>::new(),
                                ::core::option::Option::Some(__autumn_match) => {
                                    let mut select_sql = ::std::format!(
                                        "SELECT \"{tbl}\".id FROM \"{tbl}\" JOIN \"{tbl}__fts\" ON \"{tbl}__fts\".rowid = \"{tbl}\".id WHERE \"{tbl}__fts\" MATCH $1",
                                        tbl = #table_name
                                    );
                                    if #config_soft_delete {
                                        select_sql.push_str(&::std::format!(" AND \"{tbl}\".deleted_at IS NULL", tbl = #table_name));
                                    }
                                    let __autumn_order = ::std::format!(
                                        " ORDER BY bm25(\"{tbl}__fts\", {weights}), \"{tbl}\".id DESC",
                                        tbl = #table_name, weights = __autumn_bm25_weights
                                    );
                                    if let ::core::option::Option::Some(ref _t) = tenant_id {
                                        select_sql.push_str(&::std::format!(" AND \"{tbl}\".tenant_id = $2", tbl = #table_name));
                                        select_sql.push_str(&__autumn_order);
                                        select_sql.push_str(" LIMIT $3 OFFSET $4");
                                    } else {
                                        select_sql.push_str(&__autumn_order);
                                        select_sql.push_str(" LIMIT $2 OFFSET $3");
                                    }

                                    if #config_tenant_scoped {
                                        if let ::core::option::Option::Some(ref t) = tenant_id {
                                            ::autumn_web::reexports::diesel::sql_query(select_sql)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                                .load::<SearchId>(&mut conn)
                                                .await?
                                        } else {
                                            ::autumn_web::reexports::diesel::sql_query(select_sql)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                                .load::<SearchId>(&mut conn)
                                                .await?
                                        }
                                    } else {
                                        ::autumn_web::reexports::diesel::sql_query(select_sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                            .load::<SearchId>(&mut conn)
                                            .await?
                                    }
                                }
                            }
                        };
                        (total, ids)
                    }},
                };

                let id_list: Vec<i64> = ids.into_iter().map(|s| s.id).collect();
                if id_list.is_empty() {
                    return Ok(::autumn_web::pagination::Page::new(Vec::new(), total, req));
                }

                let mut records_query = #table_ident::table
                    .filter(#table_ident::id.eq_any(&id_list))
                    .into_boxed();
                #second_stage_soft_delete_filter
                #second_stage_tenant_filter
                let records = records_query
                    .select(#model_name::as_select())
                    .load::<#model_name>(&mut conn)
                    .await?;

                let mut record_map: ::std::collections::HashMap<i64, #model_name> = records
                    .into_iter()
                    .map(|r| (r.id, r))
                    .collect();

                let sorted_records: Vec<#model_name> = id_list
                    .iter()
                    .filter_map(|id| record_map.remove(id))
                    .collect();

                Ok(::autumn_web::pagination::Page::new(sorted_records, total, req))
            }
        };
        (search_methods, search_one_shard_helpers)
    } else {
        (quote! {}, quote! {})
    };

    // ── #1841: owner-scoped full-text search (`search_page_scoped`) ──────
    //
    // Emitted only when the repository is both `searchable` and `owner =` scoped. It
    // clones `search_page` and adds the owner filter to all three query phases — the
    // COUNT raw SQL, the id-SELECT raw SQL, and the typed hydration query — so
    // `total`, the paged id set, and the hydrated rows agree and none can leak
    // another user's rows. The owner id is bound as a positional parameter, never
    // string-interpolated; the parameter index shifts by one when tenant scoping
    // already occupies `$3`, mirroring the tenant code's `$3/$4/$5` arity handling.
    let (search_page_scoped_trait_method, search_page_scoped_impl_method) = if let (
        true,
        ::core::option::Option::Some(owner_col),
        ::core::option::Option::Some(owner_col_name),
    ) = (
        config.searchable,
        owner_col_ident.as_ref(),
        config.owner_column.as_deref(),
    ) {
        // Owner clause literals for the two positional slots the runtime SQL
        // builder can land the owner filter on: `$3` (no tenant param) or
        // `$4` (tenant occupies `$3`). Built at macro-expansion time from the
        // trusted column ident, so the runtime string only ever concatenates
        // a fixed, developer-declared identifier — never request input.
        let owner_and_p3 = format!(" AND {owner_col_name} = $3");
        let owner_and_p4 = format!(" AND {owner_col_name} = $4");

        // #1910 SQLite owner clause literals. The sqlite arm renumbers positional
        // slots from `$1` (the FTS5 MATCH string replaces Postgres's `$1`/`$2`
        // language+query pair), so the owner filter lands on `$2` (no tenant) or
        // `$3` (tenant occupies `$2`). Same trusted developer-declared identifier
        // as the pg literals — never request input.
        let owner_sqlite_p2 = format!(" AND \"{table_name}\".\"{owner_col_name}\" = $2");
        let owner_sqlite_p3 = format!(" AND \"{table_name}\".\"{owner_col_name}\" = $3");

        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
            }
        } else {
            quote! {
                let tenant_id = ::core::option::Option::None::<::std::string::String>;
            }
        };
        // #1910 SQLite FTS5 setup for the owner-scoped search (see the sibling
        // `sqlite_fts_setup` in the unscoped searchable block for the full
        // rationale — external-content FTS5 vtable, unicode61 tokenizer, bm25
        // ranking, and the fail-closed `sqlite_fts5_match_query` sanitizer).
        // Recomputed locally here because the scoped block is a separate `if let`
        // and cannot see the unscoped block's binding.
        let sqlite_fts_setup = quote! {
            let mut __autumn_bm25_weights: ::std::vec::Vec<&'static str> = ::std::vec::Vec::new();
            for (_, __autumn_weight) in <#model_name as ::autumn_web::repository::AutumnSearchableModel>::SEARCH_FIELDS {
                __autumn_bm25_weights.push(match *__autumn_weight {
                    'A' => "10.0",
                    'B' => "5.0",
                    'C' => "2.0",
                    _ => "1.0",
                });
            }
            let __autumn_bm25_weights = __autumn_bm25_weights.join(", ");
            let __autumn_fts_match_opt =
                ::autumn_web::repository::sqlite_fts5_match_query(query);
        };
        let search_page_cross_shard_guard = if config.sharded && config.tenant_scoped {
            quote! {
                if self.across_tenants && self.__autumn_shards.is_some() {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard search_page is not supported: \
                             across_tenants() fans out unpaginated reads only; \
                             page a specific shard instead"
                        )
                    );
                }
            }
        } else {
            quote! {}
        };
        let second_stage_owner_filter = quote! {
            records_query = records_query.filter(#table_ident::#owner_col.eq(owner_id));
        };

        let trait_method = quote! {
            /// Owner-scoped full-text search: like [`search_page`](Self::search_page)
            /// but every phase (`COUNT`, the ranked id `SELECT`, and the typed
            /// hydration) is filtered to rows owned by `owner_id`, so an
            /// owner-scoped `/search` endpoint can never return another user's
            /// rows (issue #1841). A nullable owner column never matches NULL
            /// (unowned) rows.
            fn search_page_scoped(
                &self,
                owner_id: i64,
                query: &str,
                req: &::autumn_web::pagination::PageRequest,
            ) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>>> + Send;
        };

        let impl_method = quote! {
            async fn search_page_scoped(
                &self,
                owner_id: i64,
                query: &str,
                req: &::autumn_web::pagination::PageRequest,
            ) -> ::autumn_web::AutumnResult<::autumn_web::pagination::Page<#model_name>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                #search_page_cross_shard_guard

                if query.trim().is_empty() {
                    return Ok(::autumn_web::pagination::Page::new(Vec::new(), 0, req));
                }

                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                struct SearchId {
                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                    id: i64,
                }

                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                struct SearchCount {
                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                    count: i64,
                }

                #tenant_id_setup
                let mut conn = self.__autumn_acquire_read_conn().await?;
                let limit = req.limit();
                let offset = req.offset();

                // ── ranked id page and its total (owner-filtered) ──
                let (total, ids) = ::autumn_web::backend_select! {
                    pg => {{
                        // The page carries the match total as COUNT(*) OVER (), so the
                        // match set is read once. `OFFSET 0` keeps the subquery from
                        // being pulled up: the window then holds only (id, score) and the
                        // sort stays a top-N heapsort. A page past the end has no row to
                        // carry the total, so it falls back to a COUNT; an empty first
                        // page means no match at all.
                        #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                        struct SearchPageRow {
                            #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                            id: i64,
                            #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                            total: i64,
                        }

                        let language = <#model_name as ::autumn_web::repository::AutumnSearchableModel>::SEARCH_LANGUAGE;
                        let rows: ::std::vec::Vec<SearchPageRow> = {
                            let mut select_sql = format!(
                                "SELECT id, COUNT(*) OVER ()::bigint AS total FROM (SELECT id, ts_rank_cd(search_vector, websearch_to_tsquery($1::regconfig, $2)) AS score FROM \"{}\" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2)",
                                #table_name
                            );
                            if #config_soft_delete {
                                select_sql.push_str(" AND deleted_at IS NULL");
                            }
                            if #config_tenant_scoped {
                                if let ::core::option::Option::Some(ref _t) = tenant_id {
                                    select_sql.push_str(" AND tenant_id = $3");
                                    select_sql.push_str(#owner_and_p4);
                                    select_sql.push_str(" OFFSET 0) AS hits ORDER BY score DESC, id DESC");
                                    select_sql.push_str(" LIMIT $5 OFFSET $6");
                                } else {
                                    select_sql.push_str(#owner_and_p3);
                                    select_sql.push_str(" OFFSET 0) AS hits ORDER BY score DESC, id DESC");
                                    select_sql.push_str(" LIMIT $4 OFFSET $5");
                                }
                            } else {
                                select_sql.push_str(#owner_and_p3);
                                select_sql.push_str(" OFFSET 0) AS hits ORDER BY score DESC, id DESC");
                                select_sql.push_str(" LIMIT $4 OFFSET $5");
                            }

                            if #config_tenant_scoped {
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::reexports::diesel::sql_query(select_sql)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                        .load::<SearchPageRow>(&mut conn)
                                        .await?
                                } else {
                                    ::autumn_web::reexports::diesel::sql_query(select_sql)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                        .load::<SearchPageRow>(&mut conn)
                                        .await?
                                }
                            } else {
                                ::autumn_web::reexports::diesel::sql_query(select_sql)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                    .load::<SearchPageRow>(&mut conn)
                                    .await?
                            }
                        };
                        let total = match rows.first() {
                            ::core::option::Option::Some(row) => row.total,
                            ::core::option::Option::None if offset == 0 => 0,
                            ::core::option::Option::None => {
                                let mut count_sql = format!(
                                    "SELECT COUNT(*) AS count FROM \"{}\" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2)",
                                    #table_name
                                );
                                if #config_soft_delete {
                                    count_sql.push_str(" AND deleted_at IS NULL");
                                }
                                if #config_tenant_scoped {
                                    if let ::core::option::Option::Some(ref _t) = tenant_id {
                                        count_sql.push_str(" AND tenant_id = $3");
                                        count_sql.push_str(#owner_and_p4);
                                    } else {
                                        count_sql.push_str(#owner_and_p3);
                                    }
                                } else {
                                    count_sql.push_str(#owner_and_p3);
                                }

                                if #config_tenant_scoped {
                                    if let ::core::option::Option::Some(ref t) = tenant_id {
                                        ::autumn_web::reexports::diesel::sql_query(count_sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                            .get_result::<SearchCount>(&mut conn)
                                            .await?
                                            .count
                                    } else {
                                        ::autumn_web::reexports::diesel::sql_query(count_sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                            .get_result::<SearchCount>(&mut conn)
                                            .await?
                                            .count
                                    }
                                } else {
                                    ::autumn_web::reexports::diesel::sql_query(count_sql)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(language)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(query)
                                        .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                        .get_result::<SearchCount>(&mut conn)
                                        .await?
                                        .count
                                }
                            }
                        };
                        let ids: ::std::vec::Vec<SearchId> =
                            rows.into_iter().map(|row| SearchId { id: row.id }).collect();
                        (total, ids)
                    }},
                    sqlite => {{
                        let total = {
                            #sqlite_fts_setup
                            match __autumn_fts_match_opt {
                                // Fail-closed: no usable tokens ⇒ zero total, no query.
                                ::core::option::Option::None => 0_i64,
                                ::core::option::Option::Some(__autumn_match) => {
                                    let mut count_sql = ::std::format!(
                                        "SELECT COUNT(*) AS count FROM \"{tbl}\" JOIN \"{tbl}__fts\" ON \"{tbl}__fts\".rowid = \"{tbl}\".id WHERE \"{tbl}__fts\" MATCH $1",
                                        tbl = #table_name
                                    );
                                    if #config_soft_delete {
                                        count_sql.push_str(&::std::format!(" AND \"{tbl}\".deleted_at IS NULL", tbl = #table_name));
                                    }
                                    if #config_tenant_scoped {
                                        if let ::core::option::Option::Some(ref _t) = tenant_id {
                                            count_sql.push_str(&::std::format!(" AND \"{tbl}\".tenant_id = $2", tbl = #table_name));
                                            count_sql.push_str(#owner_sqlite_p3);
                                        } else {
                                            count_sql.push_str(#owner_sqlite_p2);
                                        }
                                    } else {
                                        count_sql.push_str(#owner_sqlite_p2);
                                    }

                                    if #config_tenant_scoped {
                                        if let ::core::option::Option::Some(ref t) = tenant_id {
                                            ::autumn_web::reexports::diesel::sql_query(count_sql)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                                .get_result::<SearchCount>(&mut conn)
                                                .await?
                                                .count
                                        } else {
                                            ::autumn_web::reexports::diesel::sql_query(count_sql)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                                .get_result::<SearchCount>(&mut conn)
                                                .await?
                                                .count
                                        }
                                    } else {
                                        ::autumn_web::reexports::diesel::sql_query(count_sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                            .get_result::<SearchCount>(&mut conn)
                                            .await?
                                            .count
                                    }
                                }
                            }
                        };
                        let ids = {
                            #sqlite_fts_setup
                            match __autumn_fts_match_opt {
                                // Fail-closed: no usable tokens ⇒ empty page, no query.
                                ::core::option::Option::None => ::std::vec::Vec::<SearchId>::new(),
                                ::core::option::Option::Some(__autumn_match) => {
                                    let mut select_sql = ::std::format!(
                                        "SELECT \"{tbl}\".id FROM \"{tbl}\" JOIN \"{tbl}__fts\" ON \"{tbl}__fts\".rowid = \"{tbl}\".id WHERE \"{tbl}__fts\" MATCH $1",
                                        tbl = #table_name
                                    );
                                    if #config_soft_delete {
                                        select_sql.push_str(&::std::format!(" AND \"{tbl}\".deleted_at IS NULL", tbl = #table_name));
                                    }
                                    let __autumn_order = ::std::format!(
                                        " ORDER BY bm25(\"{tbl}__fts\", {weights}), \"{tbl}\".id DESC",
                                        tbl = #table_name, weights = __autumn_bm25_weights
                                    );
                                    if #config_tenant_scoped {
                                        if let ::core::option::Option::Some(ref _t) = tenant_id {
                                            select_sql.push_str(&::std::format!(" AND \"{tbl}\".tenant_id = $2", tbl = #table_name));
                                            select_sql.push_str(#owner_sqlite_p3);
                                            select_sql.push_str(&__autumn_order);
                                            select_sql.push_str(" LIMIT $4 OFFSET $5");
                                        } else {
                                            select_sql.push_str(#owner_sqlite_p2);
                                            select_sql.push_str(&__autumn_order);
                                            select_sql.push_str(" LIMIT $3 OFFSET $4");
                                        }
                                    } else {
                                        select_sql.push_str(#owner_sqlite_p2);
                                        select_sql.push_str(&__autumn_order);
                                        select_sql.push_str(" LIMIT $3 OFFSET $4");
                                    }

                                    if #config_tenant_scoped {
                                        if let ::core::option::Option::Some(ref t) = tenant_id {
                                            ::autumn_web::reexports::diesel::sql_query(select_sql)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(t)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                                .load::<SearchId>(&mut conn)
                                                .await?
                                        } else {
                                            ::autumn_web::reexports::diesel::sql_query(select_sql)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                                .load::<SearchId>(&mut conn)
                                                .await?
                                        }
                                    } else {
                                        ::autumn_web::reexports::diesel::sql_query(select_sql)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__autumn_match)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(owner_id)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                            .load::<SearchId>(&mut conn)
                                            .await?
                                    }
                                }
                            }
                        };
                        (total, ids)
                    }},
                };

                let id_list: Vec<i64> = ids.into_iter().map(|s| s.id).collect();
                if id_list.is_empty() {
                    return Ok(::autumn_web::pagination::Page::new(Vec::new(), total, req));
                }

                // ── typed hydration (owner-filtered) ──
                let mut records_query = #table_ident::table
                    .filter(#table_ident::id.eq_any(&id_list))
                    .into_boxed();
                #second_stage_soft_delete_filter
                #second_stage_tenant_filter
                #second_stage_owner_filter
                let records = records_query
                    .select(#model_name::as_select())
                    .load::<#model_name>(&mut conn)
                    .await?;

                let mut record_map: ::std::collections::HashMap<i64, #model_name> = records
                    .into_iter()
                    .map(|r| (r.id, r))
                    .collect();

                let sorted_records: Vec<#model_name> = id_list
                    .iter()
                    .filter_map(|id| record_map.remove(id))
                    .collect();

                Ok(::autumn_web::pagination::Page::new(sorted_records, total, req))
            }
        };
        (trait_method, impl_method)
    } else {
        (quote! {}, quote! {})
    };

    let upsert_set_ext_impl = quote! {};
    let upsert_execution_ext_impl = quote! {};
    let correlate_ext_impl = quote! {};
    ReadSurface {
        soft_delete_trait_methods,
        soft_delete_impl_methods,
        find_by_id_impl,
        find_all_impl,
        find_all_one_shard_helper,
        find_by_id_one_shard_helper,
        count_impl,
        count_one_shard_helper,
        exists_by_id_impl,
        exists_by_id_one_shard_helper,
        bulk_trait_methods,
        upsert_many_impl_method,
        search_trait_methods,
        search_impl_methods,
        search_one_shard_helpers,
        search_page_scoped_trait_method,
        search_page_scoped_impl_method,
        upsert_set_ext_impl,
        upsert_execution_ext_impl,
        correlate_ext_impl,
        soft_delete_one_shard_helpers,
        search_compile_check,
        internal_hooks_defn,
    }
}
