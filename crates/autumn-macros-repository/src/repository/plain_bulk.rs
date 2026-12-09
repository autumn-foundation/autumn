//! Plain bulk CRUD bodies: insert many and mutate many.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use super::config::RepoConfig;
use super::dependent::DependentCascade;
use super::history::{vh_batch_ts, vh_collect_ts, vh_insert_ts};

pub(super) struct PlainInsertMany {
    pub(super) save_many_body: TokenStream,
    pub(super) save_many_skip_invalid_body: TokenStream,
}

/// What [`emit_plain_insert_many`] needs beyond [`RepoConfig`].
pub(super) struct PlainInsertManyInputs<'a> {
    /// Validation spliced ahead of one loaded insert row.
    pub(super) validate_row_result: &'a TokenStream,
    /// Counter-cache token: `serialize`.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache token: `after insert`.
    pub(super) cc_after_insert: &'a TokenStream,
    /// Counter-cache token: `after insert chunk`.
    pub(super) cc_after_insert_chunk: &'a TokenStream,
}

/// The bulk insert bodies of [`emit_crud_bodies_plain`].
///
/// Clone class: shares the `SQLite` insert-one-row-at-a-time fallback loop
/// with its sibling [`emit_hooked_insert_many`] -- see that function's doc
/// comment for the full clone-class note (15 copies total, linked not
/// merged, drift caught by `sqlite_insert_fallback_loops_are_identical`).
///
/// [`emit_crud_bodies_plain`]: super::plain::emit_crud_bodies_plain
/// [`emit_hooked_insert_many`]: super::hooked_bulk::emit_hooked_insert_many
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_plain_insert_many(
    config: &RepoConfig,
    inputs: &PlainInsertManyInputs<'_>,
) -> PlainInsertMany {
    let PlainInsertManyInputs {
        validate_row_result,
        cc_serialize,
        cc_after_insert,
        cc_after_insert_chunk,
    } = *inputs;
    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let new_name = format_ident!("New{model_name}");
    let tenant_extra = usize::from(config.tenant_scoped);

    let save_many_body = if config.tenant_scoped && config.versioned {
        let vh_r = vh_batch_ts(false, &quote! { conn }, &{
            let collect = vh_collect_ts(
                "insert",
                false,
                &quote! { r },
                None,
                model_name,
                config.ledgered,
            );
            quote! {
                for r in &chunk_inserted {
                    #collect
                }
            }
        });
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::repository::AutumnColumnCountSpecific as _;
            use ::autumn_web::repository::AutumnColumnCountFallback as _;
            if new.is_empty() {
                return Ok(Vec::new());
            }
            let tenant_id = if self.across_tenants {
                ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
            } else {
                let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let tenant_id = tenant_id.as_ref();
            let mut conn = self.__autumn_acquire_conn().await?;

            ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                async move {
                    #cc_serialize
                    let mut inserted = Vec::new();
                    let cols = (&new[0]).__autumn_column_count() + #tenant_extra;
                    let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
                    for chunk in new.chunks(chunk_size) {
                        let chunk_inserted = if let ::core::option::Option::Some(t) = tenant_id {
                            let values: Vec<_> = chunk.iter().cloned().map(|item| ::autumn_web::tenancy::TenantInsertable::tenant_values(item, t)).collect();
                            ::autumn_web::backend_select! {
                    pg => {
                        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            .values(values)
                            .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                            .await
                    },
                    sqlite => {
                        let mut __autumn_inserted = ::std::vec::Vec::new();
                        let mut __autumn_res: ::core::result::Result<(), ::autumn_web::reexports::diesel::result::Error> =
                            ::core::result::Result::Ok(());
                        for __autumn_row in values {
                            match ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(__autumn_row)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                            {
                                ::core::result::Result::Ok(__r) => __autumn_inserted.push(__r),
                                ::core::result::Result::Err(__e) => { __autumn_res = ::core::result::Result::Err(__e); break; }
                            }
                        }
                        __autumn_res.map(|()| __autumn_inserted)
                    },
                }
                        } else {
                            ::autumn_web::backend_select! {
                    pg => {
                        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            .values(chunk.to_vec())
                            .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                            .await
                    },
                    sqlite => {
                        let mut __autumn_inserted = ::std::vec::Vec::new();
                        let mut __autumn_res: ::core::result::Result<(), ::autumn_web::reexports::diesel::result::Error> =
                            ::core::result::Result::Ok(());
                        for __autumn_row in chunk.to_vec() {
                            match ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(__autumn_row)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                            {
                                ::core::result::Result::Ok(__r) => __autumn_inserted.push(__r),
                                ::core::result::Result::Err(__e) => { __autumn_res = ::core::result::Result::Err(__e); break; }
                            }
                        }
                        __autumn_res.map(|()| __autumn_inserted)
                    },
                }
                        }
                        .map_err(::autumn_web::AutumnError::from)?;
                        #vh_r
                        #cc_after_insert_chunk
                        inserted.extend(chunk_inserted);
                    }
                    Ok(inserted)
                }
                .scope_boxed()
            })
            .await
        }
    } else if config.tenant_scoped {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::repository::AutumnColumnCountSpecific as _;
            use ::autumn_web::repository::AutumnColumnCountFallback as _;
            if new.is_empty() {
                return Ok(Vec::new());
            }
            let tenant_id = if self.across_tenants {
                ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
            } else {
                let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let tenant_id = tenant_id.as_ref();
            let mut conn = self.__autumn_acquire_conn().await?;

            ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                async move {
                    #cc_serialize
                    let mut inserted = Vec::new();
                    let cols = (&new[0]).__autumn_column_count() + #tenant_extra;
                    let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
                    for chunk in new.chunks(chunk_size) {
                        let chunk_inserted = if let ::core::option::Option::Some(t) = tenant_id {
                            let values: Vec<_> = chunk.iter().cloned().map(|item| ::autumn_web::tenancy::TenantInsertable::tenant_values(item, t)).collect();
                            ::autumn_web::backend_select! {
                    pg => {
                        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            .values(values)
                            .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                            .await
                    },
                    sqlite => {
                        let mut __autumn_inserted = ::std::vec::Vec::new();
                        let mut __autumn_res: ::core::result::Result<(), ::autumn_web::reexports::diesel::result::Error> =
                            ::core::result::Result::Ok(());
                        for __autumn_row in values {
                            match ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(__autumn_row)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                            {
                                ::core::result::Result::Ok(__r) => __autumn_inserted.push(__r),
                                ::core::result::Result::Err(__e) => { __autumn_res = ::core::result::Result::Err(__e); break; }
                            }
                        }
                        __autumn_res.map(|()| __autumn_inserted)
                    },
                }
                        } else {
                            ::autumn_web::backend_select! {
                    pg => {
                        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            .values(chunk.to_vec())
                            .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                            .await
                    },
                    sqlite => {
                        let mut __autumn_inserted = ::std::vec::Vec::new();
                        let mut __autumn_res: ::core::result::Result<(), ::autumn_web::reexports::diesel::result::Error> =
                            ::core::result::Result::Ok(());
                        for __autumn_row in chunk.to_vec() {
                            match ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(__autumn_row)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                            {
                                ::core::result::Result::Ok(__r) => __autumn_inserted.push(__r),
                                ::core::result::Result::Err(__e) => { __autumn_res = ::core::result::Result::Err(__e); break; }
                            }
                        }
                        __autumn_res.map(|()| __autumn_inserted)
                    },
                }
                        }
                        .map_err(::autumn_web::AutumnError::from)?;
                        #cc_after_insert_chunk
                        inserted.extend(chunk_inserted);
                    }
                    Ok(inserted)
                }
                .scope_boxed()
            })
            .await
        }
    } else if config.versioned {
        let vh_r = vh_batch_ts(false, &quote! { conn }, &{
            let collect = vh_collect_ts(
                "insert",
                false,
                &quote! { r },
                None,
                model_name,
                config.ledgered,
            );
            quote! {
                for r in &chunk_inserted {
                    #collect
                }
            }
        });
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::repository::AutumnColumnCountSpecific as _;
            use ::autumn_web::repository::AutumnColumnCountFallback as _;
            if new.is_empty() {
                return Ok(Vec::new());
            }
            let mut conn = self.__autumn_acquire_conn().await?;

            ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                async move {
                    #cc_serialize
                    let mut inserted = Vec::new();
                    let cols = (&new[0]).__autumn_column_count() + #tenant_extra;
                    let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
                    for chunk in new.chunks(chunk_size) {
                        let chunk_inserted = ::autumn_web::backend_select! {
                    pg => {
                        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            .values(chunk.to_vec())
                            .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                            .await
                    },
                    sqlite => {
                        let mut __autumn_inserted = ::std::vec::Vec::new();
                        let mut __autumn_res: ::core::result::Result<(), ::autumn_web::reexports::diesel::result::Error> =
                            ::core::result::Result::Ok(());
                        for __autumn_row in chunk.to_vec() {
                            match ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(__autumn_row)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                            {
                                ::core::result::Result::Ok(__r) => __autumn_inserted.push(__r),
                                ::core::result::Result::Err(__e) => { __autumn_res = ::core::result::Result::Err(__e); break; }
                            }
                        }
                        __autumn_res.map(|()| __autumn_inserted)
                    },
                }
                            .map_err(::autumn_web::AutumnError::from)?;
                        #vh_r
                        #cc_after_insert_chunk
                        inserted.extend(chunk_inserted);
                    }
                    Ok(inserted)
                }
                .scope_boxed()
            })
            .await
        }
    } else {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::repository::AutumnColumnCountSpecific as _;
            use ::autumn_web::repository::AutumnColumnCountFallback as _;
            if new.is_empty() {
                return Ok(Vec::new());
            }
            let mut conn = self.__autumn_acquire_conn().await?;

            ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                async move {
                    #cc_serialize
                    let mut inserted = Vec::new();
                    let cols = (&new[0]).__autumn_column_count() + #tenant_extra;
                    let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
                    for chunk in new.chunks(chunk_size) {
                        let chunk_inserted = ::autumn_web::backend_select! {
                    pg => {
                        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            .values(chunk.to_vec())
                            .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                            .await
                    },
                    sqlite => {
                        let mut __autumn_inserted = ::std::vec::Vec::new();
                        let mut __autumn_res: ::core::result::Result<(), ::autumn_web::reexports::diesel::result::Error> =
                            ::core::result::Result::Ok(());
                        for __autumn_row in chunk.to_vec() {
                            match ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(__autumn_row)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                            {
                                ::core::result::Result::Ok(__r) => __autumn_inserted.push(__r),
                                ::core::result::Result::Err(__e) => { __autumn_res = ::core::result::Result::Err(__e); break; }
                            }
                        }
                        __autumn_res.map(|()| __autumn_inserted)
                    },
                }
                            .map_err(::autumn_web::AutumnError::from)?;
                        #cc_after_insert_chunk
                        inserted.extend(chunk_inserted);
                    }
                    Ok(inserted)
                }
                .scope_boxed()
            })
            .await
        }
    };

    let save_many_skip_invalid_body = {
        let vh_skip_batch = if config.versioned {
            let collect = vh_collect_ts(
                "insert",
                false,
                &quote! { r },
                None,
                model_name,
                config.ledgered,
            );
            vh_batch_ts(
                false,
                &quote! { conn },
                &quote! { for r in &results { #collect } },
            )
        } else {
            quote! {}
        };
        let vh_skip_row = if config.versioned {
            let vh = vh_insert_ts(
                table_name,
                "insert",
                false,
                &quote! { model },
                None,
                &quote! { conn },
                model_name,
                config.ledgered,
            );
            quote! { #vh }
        } else {
            quote! {}
        };

        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                } else {
                    let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let tenant_id = tenant_id.as_ref();
            }
        } else {
            quote! {}
        };

        let insert_expr_conn = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(t) = tenant_id {
                    let values: Vec<_> = chunk.iter().cloned().map(|item| ::autumn_web::tenancy::TenantInsertable::tenant_values(item, t)).collect();
                    ::autumn_web::backend_select! {
                    pg => {
                        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            .values(values)
                            .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                            .await
                    },
                    sqlite => {
                        let mut __autumn_inserted = ::std::vec::Vec::new();
                        let mut __autumn_res: ::core::result::Result<(), ::autumn_web::reexports::diesel::result::Error> =
                            ::core::result::Result::Ok(());
                        for __autumn_row in values {
                            match ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(__autumn_row)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                            {
                                ::core::result::Result::Ok(__r) => __autumn_inserted.push(__r),
                                ::core::result::Result::Err(__e) => { __autumn_res = ::core::result::Result::Err(__e); break; }
                            }
                        }
                        __autumn_res.map(|()| __autumn_inserted)
                    },
                }
                } else {
                    ::autumn_web::backend_select! {
                    pg => {
                        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            .values(chunk.to_vec())
                            .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                            .await
                    },
                    sqlite => {
                        let mut __autumn_inserted = ::std::vec::Vec::new();
                        let mut __autumn_res: ::core::result::Result<(), ::autumn_web::reexports::diesel::result::Error> =
                            ::core::result::Result::Ok(());
                        for __autumn_row in chunk.to_vec() {
                            match ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(__autumn_row)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                            {
                                ::core::result::Result::Ok(__r) => __autumn_inserted.push(__r),
                                ::core::result::Result::Err(__e) => { __autumn_res = ::core::result::Result::Err(__e); break; }
                            }
                        }
                        __autumn_res.map(|()| __autumn_inserted)
                    },
                }
                }
            }
        } else {
            quote! {
                ::autumn_web::backend_select! {
                    pg => {
                        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            .values(chunk.to_vec())
                            .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                            .await
                    },
                    sqlite => {
                        let mut __autumn_inserted = ::std::vec::Vec::new();
                        let mut __autumn_res: ::core::result::Result<(), ::autumn_web::reexports::diesel::result::Error> =
                            ::core::result::Result::Ok(());
                        for __autumn_row in chunk.to_vec() {
                            match ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(__autumn_row)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                            {
                                ::core::result::Result::Ok(__r) => __autumn_inserted.push(__r),
                                ::core::result::Result::Err(__e) => { __autumn_res = ::core::result::Result::Err(__e); break; }
                            }
                        }
                        __autumn_res.map(|()| __autumn_inserted)
                    },
                }
            }
        };

        let row_insert_expr_conn = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(t) = tenant_id {
                    let values = ::autumn_web::tenancy::TenantInsertable::tenant_values(item.clone(), t);
                    ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                        .values(values)
                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                        .await
                } else {
                    ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                        .values(item.clone())
                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                        .await
                }
            }
        } else {
            quote! {
                ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                    .values(item.clone())
                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                    .await
            }
        };

        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::repository::AutumnColumnCountSpecific as _;
            use ::autumn_web::repository::AutumnColumnCountFallback as _;

            if new.is_empty() {
                return Ok((Vec::new(), Vec::new()));
            }

            #tenant_id_setup
            let mut conn = self.__autumn_acquire_conn().await?;
            let mut successes = Vec::new();
            let mut failures = Vec::new();

            // #2586: run the model's `#[validate]` rules first and report a
            // rejected row by index, keeping the partial-success contract.
            // Only the surviving indices are recorded here; the rows are
            // re-collected below solely when something was dropped, so a
            // model with no rules still writes from the caller's slice with
            // no extra clone.
            let mut __autumn_kept: ::std::vec::Vec<usize> =
                ::std::vec::Vec::with_capacity(new.len());
            for (idx, __autumn_row) in new.iter().enumerate() {
                match #validate_row_result {
                    ::core::result::Result::Ok(()) => __autumn_kept.push(idx),
                    ::core::result::Result::Err(err) => failures.push((idx, err)),
                }
            }
            let __autumn_retained: ::std::vec::Vec<#new_name>;
            let new: &[#new_name] = if __autumn_kept.len() == new.len() {
                new
            } else {
                __autumn_retained =
                    __autumn_kept.iter().map(|&i| new[i].clone()).collect();
                &__autumn_retained
            };
            if new.is_empty() {
                return Ok((successes, failures));
            }

            let mut offset = 0;
            let cols = (&new[0]).__autumn_column_count() + #tenant_extra;
            let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
            for chunk in new.chunks(chunk_size) {
                let batch_res = ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                    async move {
                        #cc_serialize
                        let results = (#insert_expr_conn)
                            .map_err(::autumn_web::AutumnError::from)?;
                        #vh_skip_batch
                        // #1325: renamed rather than referenced directly so
                        // the shared `#cc_after_insert_chunk` fragment sees
                        // the binding it expects on every insert path.
                        let chunk_inserted = results;
                        #cc_after_insert_chunk
                        Ok(chunk_inserted)
                    }
                    .scope_boxed()
                })
                .await;

                match batch_res {
                    Ok(results) => {
                        successes.extend(results);
                    }
                    Err(batch_err) => {
                        let is_constraint_error = if let ::core::option::Option::Some(diesel_err) = batch_err.downcast_ref::<::autumn_web::reexports::diesel::result::Error>() {
                            match diesel_err {
                                ::autumn_web::reexports::diesel::result::Error::DatabaseError(kind, _) => {
                                    match kind {
                                        ::autumn_web::reexports::diesel::result::DatabaseErrorKind::UniqueViolation |
                                        ::autumn_web::reexports::diesel::result::DatabaseErrorKind::ForeignKeyViolation |
                                        ::autumn_web::reexports::diesel::result::DatabaseErrorKind::NotNullViolation |
                                        ::autumn_web::reexports::diesel::result::DatabaseErrorKind::CheckViolation => true,
                                        _ => false,
                                    }
                                }
                                _ => false,
                            }
                        } else {
                            false
                        };

                        if !is_constraint_error {
                            return ::core::result::Result::Err(batch_err);
                        }

                        // Fallback to row-by-row insertion for this chunk.
                        // #2586: chunks index into the retained rows, so map
                        // back to the caller's index before reporting.
                        for (idx, item) in chunk.iter().enumerate() {
                            let global_idx = __autumn_kept[offset + idx];
                            let res = ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                                async move {
                                    #cc_serialize
                                    let model = (#row_insert_expr_conn)
                                        .map_err(::autumn_web::AutumnError::from)?;
                                    #vh_skip_row
                                    // See the batch path above: renamed for
                                    // the shared `#cc_after_insert` fragment.
                                    let record = model;
                                    #cc_after_insert
                                    Ok(record)
                                }
                                .scope_boxed()
                            })
                            .await;
                            match res {
                                Ok(model) => successes.push(model),
                                Err(err) => failures.push((global_idx, err)),
                            }
                        }
                    }
                }
                offset += chunk.len();
            }
            Ok((successes, failures))
        }
    };

    PlainInsertMany {
        save_many_body,
        save_many_skip_invalid_body,
    }
}

#[allow(clippy::struct_field_names)]
pub(super) struct PlainMutateMany {
    pub(super) update_many_body: TokenStream,
    pub(super) delete_many_body: TokenStream,
    pub(super) upsert_many_body: TokenStream,
}

/// What [`emit_plain_mutate_many`] needs beyond [`RepoConfig`].
pub(super) struct PlainMutateManyInputs<'a> {
    /// The `dependent(...)` cascade arms the delete-many body splices in.
    pub(super) cascade: &'a DependentCascade,
    /// Counter-cache token: `serialize`.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache token: `capture many`.
    pub(super) cc_capture_many: &'a TokenStream,
    /// Counter-cache token: `after update chunk`.
    pub(super) cc_after_update_chunk: &'a TokenStream,
    /// Counter-cache token: `after upsert chunk`.
    pub(super) cc_after_upsert_chunk: &'a TokenStream,
    /// Counter-cache token: `before delete chunk`.
    pub(super) cc_before_delete_chunk: &'a TokenStream,
}

/// The bulk update, delete and upsert bodies of [`emit_crud_bodies_plain`].
///
/// [`emit_crud_bodies_plain`]: super::plain::emit_crud_bodies_plain
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_plain_mutate_many(
    config: &RepoConfig,
    inputs: &PlainMutateManyInputs<'_>,
) -> PlainMutateMany {
    let PlainMutateManyInputs {
        cascade,
        cc_serialize,
        cc_capture_many,
        cc_after_update_chunk,
        cc_after_upsert_chunk,
        cc_before_delete_chunk,
    } = *inputs;
    let DependentCascade {
        delete_many_compiletime_cascade,
        delete_many_runtime_cascade,
        delete_many_cascade_tx_bind,
        delete_many_cascade_tx_ok,
        delete_many_cascade_no_hooks_tail,
        ..
    } = cascade;
    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let tenant_extra = usize::from(config.tenant_scoped);

    let update_many_body = {
        // Unlike the hooks-enabled `update_many`, which updates one row per
        // statement with its own derived `draft`, this path issues one
        // `UPDATE ... WHERE id = ANY(chunk) SET <changes>` per chunk and applies
        // the same changeset to every row. If `changes` reassigns a scoped
        // position field's scope column, several same-scope rows can be rescoped
        // in that one statement — the same batching race `delete_many`'s
        // chunk-size fix closes, via `rescope` instead of `compact`. Force
        // single-row chunks whenever a position field exists, so every `rescope`
        // trigger firing sees a settled table (#1358).
        let update_chunk_size: usize = if config.position.is_some() { 1 } else { 1000 };
        let vh_update_pair = if config.versioned {
            let collect = vh_collect_ts(
                "update",
                false,
                &quote! { after_rec },
                Some(&quote! { before_rec }),
                model_name,
                config.ledgered,
            );
            vh_batch_ts(
                false,
                &quote! { conn },
                &quote! {
                    for after_rec in &chunk_updated {
                        if let ::core::option::Option::Some(before_rec) = __vh_before_map.get(&after_rec.id) {
                            #collect
                        }
                    }
                },
            )
        } else {
            quote! {}
        };
        let vh_build_before_map_from_current = if config.versioned {
            quote! {
                let __vh_before_map: ::std::collections::HashMap<i64, #model_name> =
                    current_rows.iter().map(|r| (r.id, r.clone())).collect();
            }
        } else {
            quote! {}
        };
        let vh_load_before_map_no_lock_expr = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(t) = tenant_id {
                    ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).load::<#model_name>(conn).await
                } else {
                    ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).load::<#model_name>(conn).await
                }
            }
        } else {
            quote! {
                ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).load::<#model_name>(conn).await
            }
        };
        let vh_load_before_map_no_lock = if config.versioned {
            quote! {
                let mut __vh_before_map = ::std::collections::HashMap::<i64, #model_name>::new();
                for chunk in ids.chunks(1000) {
                    let load_query = #table_ident::table.filter(#table_ident::id.eq_any(chunk))
                        .order(#table_ident::id.asc());
                    let chunk_rows = #vh_load_before_map_no_lock_expr
                        .map_err(::autumn_web::AutumnError::from)?;
                    for row in chunk_rows {
                        __vh_before_map.insert(row.id, row);
                    }
                }
            }
        } else {
            quote! {}
        };

        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let tenant_id = tenant_id.as_ref();
            }
        } else {
            quote! {}
        };

        // The changeset is rebuilt fresh inside each chunk iteration below
        // (see `update_expr_conn`): encrypted columns route through diesel
        // `serialize_as`, which consumes the changeset, so it cannot be
        // borrowed or reused across loop iterations. Rebuilding per chunk
        // also avoids requiring `Clone` on hand-written changesets.
        let set_tenant_expr = quote! {};

        let load_expr = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(t) = tenant_id {
                    ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).load::<#model_name>(conn).await
                } else {
                    ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).load::<#model_name>(conn).await
                }
            }
        } else {
            quote! {
                ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).load::<#model_name>(conn).await
            }
        };

        let update_expr_conn = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(t) = tenant_id {
                    let mut diesel_changeset = changes.__to_changeset();
                    {
                        use ::autumn_web::repository::CanSetTenantId as _;
                        diesel_changeset.set_tenant_id(t.clone());
                    }
                    ::autumn_web::reexports::diesel::update(#table_ident::table.filter(#table_ident::id.eq_any(chunk)).filter(#table_ident::tenant_id.eq(t)))
                        .set(diesel_changeset)
                        .returning(#model_name::as_select())
                        .get_results::<#model_name>(conn)
                        .await
                } else {
                    ::autumn_web::reexports::diesel::update(#table_ident::table.filter(#table_ident::id.eq_any(chunk)))
                        .set(changes.__to_changeset())
                        .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                        .await
                }
            }
        } else {
            quote! {
                ::autumn_web::reexports::diesel::update(#table_ident::table.filter(#table_ident::id.eq_any(chunk)))
                    .set(changes.__to_changeset())
                    .returning(#model_name::as_select()).get_results::<#model_name>(conn)
                    .await
            }
        };

        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};

            if ids.is_empty() {
                return Ok(Vec::new());
            }

            // Deduplicate IDs so each row is updated at most once and
            // the before-state map stays accurate across chunk boundaries.
            let __ids_deduped: Vec<i64> = {
                let mut __seen = ::std::collections::HashSet::new();
                ids.iter().filter(|&&id| __seen.insert(id)).copied().collect()
            };
            let ids: &[i64] = &__ids_deduped;

            #tenant_id_setup
            #set_tenant_expr
            let mut conn = self.__autumn_acquire_conn().await?;

            if let ::core::option::Option::Some(expected_version) = changes.__autumn_lock_version_expected() {
                ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                    async move {
                        #cc_capture_many
                        // Load existing to verify versions
                        let mut current_rows = Vec::new();
                        for chunk in ids.chunks(1000) {
                            let load_query = #table_ident::table.filter(#table_ident::id.eq_any(chunk))
                                .order(#table_ident::id.asc());
                            let chunk_rows = #load_expr
                                .map_err(::autumn_web::AutumnError::from)?;
                            current_rows.extend(chunk_rows);
                        }

                        for current in &current_rows {
                            if let ::core::option::Option::Some(actual_version) = current.__autumn_lock_version_actual() {
                                if actual_version != expected_version {
                                    return Err(::autumn_web::AutumnError::conflict(
                                        ::autumn_web::RepositoryError::Conflict {
                                            id: current.id,
                                            expected_version,
                                            actual_version: ::core::option::Option::Some(actual_version),
                                        },
                                    ));
                                }
                            }
                        }

                        #vh_build_before_map_from_current

                        let mut updated = Vec::new();
                        for chunk in ids.chunks(#update_chunk_size) {
                            let chunk_updated = #update_expr_conn
                                .map_err(::autumn_web::AutumnError::from)?;
                            #vh_update_pair
                            #cc_after_update_chunk
                            updated.extend(chunk_updated);
                        }
                        Ok(updated)
                    }
                    .scope_boxed()
                })
                .await
            } else {
                ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                    async move {
                        #cc_capture_many
                        #vh_load_before_map_no_lock

                        let mut updated = Vec::new();
                        for chunk in ids.chunks(#update_chunk_size) {
                            let chunk_updated = #update_expr_conn
                                .map_err(::autumn_web::AutumnError::from)?;
                            #vh_update_pair
                            #cc_after_update_chunk
                            updated.extend(chunk_updated);
                        }
                        Ok(updated)
                    }
                    .scope_boxed()
                })
                .await
            }
        }
    };

    let delete_many_body = {
        // See the identical comment in the hooks-enabled `delete_many_body`
        // above (Codex review, issue #1358): force single-row chunks when
        // a position field exists so the per-row delete/soft-delete-compact
        // triggers never see more than one removal per statement.
        let delete_chunk_size: usize = if config.position.is_some() { 1 } else { 1000 };
        let vh_delete_load_before = if config.versioned {
            // Soft-delete preload must mirror the actual delete filter so that
            // already-deleted rows are not snapshotted as newly deleted.
            let soft_delete_filter = if config.soft_delete {
                quote! { .filter(#table_ident::deleted_at.is_null()) }
            } else {
                quote! {}
            };
            let load_chunk = if config.tenant_scoped {
                quote! {
                    let load_query = #table_ident::table
                        .filter(#table_ident::id.eq_any(chunk))
                        #soft_delete_filter;
                    let chunk_rows = if let ::core::option::Option::Some(t) = tenant_id {
                        ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).load::<#model_name>(conn).await
                    } else {
                        ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).load::<#model_name>(conn).await
                    }
                    .map_err(::autumn_web::AutumnError::from)?;
                }
            } else {
                quote! {
                    let load_query = #table_ident::table
                        .filter(#table_ident::id.eq_any(chunk))
                        #soft_delete_filter;
                    let chunk_rows = ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).load::<#model_name>(conn).await
                        .map_err(::autumn_web::AutumnError::from)?;
                }
            };
            quote! {
                // Deduplicate IDs so that duplicate inputs don't produce
                // duplicate history entries across chunk boundaries.
                let __vh_unique_ids: Vec<i64> = {
                    let mut __seen = ::std::collections::HashSet::new();
                    ids.iter().filter(|&&id| __seen.insert(id)).copied().collect()
                };
                let mut __vh_deleted_records: Vec<#model_name> = Vec::new();
                for chunk in __vh_unique_ids.chunks(1000) {
                    #load_chunk
                    __vh_deleted_records.extend(chunk_rows);
                }
            }
        } else {
            quote! {}
        };
        let vh_delete_write = if config.versioned {
            let collect = vh_collect_ts(
                "delete",
                false,
                &quote! { r },
                None,
                model_name,
                config.ledgered,
            );
            vh_batch_ts(
                false,
                &quote! { conn },
                &quote! {
                    for r in &__vh_deleted_records {
                        #collect
                    }
                },
            )
        } else {
            quote! {}
        };

        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let tenant_id = tenant_id.as_ref();
            }
        } else {
            quote! {}
        };

        // When versioned, use RETURNING id so we only write history for
        // rows that were actually mutated (BEFORE triggers can suppress
        // deletes/updates without error).
        let (delete_loop, vh_delete_filter) = if config.versioned {
            let delete_returning_expr = if config.soft_delete {
                if config.tenant_scoped {
                    quote! {
                        {
                            let query = #table_ident::table.filter(#table_ident::id.eq_any(chunk)).filter(#table_ident::deleted_at.is_null());
                            if let ::core::option::Option::Some(t) = tenant_id {
                                ::autumn_web::reexports::diesel::update(query.filter(#table_ident::tenant_id.eq(t)))
                                    .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                                    .returning(#table_ident::id)
                                    .get_results::<i64>(conn)
                                    .await
                            } else {
                                ::autumn_web::reexports::diesel::update(query)
                                    .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                                    .returning(#table_ident::id)
                                    .get_results::<i64>(conn)
                                    .await
                            }
                        }
                    }
                } else {
                    quote! {
                        ::autumn_web::reexports::diesel::update(#table_ident::table.filter(#table_ident::id.eq_any(chunk)).filter(#table_ident::deleted_at.is_null()))
                            .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                            .returning(#table_ident::id)
                            .get_results::<i64>(conn)
                            .await
                    }
                }
            } else if config.tenant_scoped {
                quote! {
                    {
                        let query = #table_ident::table.filter(#table_ident::id.eq_any(chunk));
                        if let ::core::option::Option::Some(t) = tenant_id {
                            ::autumn_web::reexports::diesel::delete(query.filter(#table_ident::tenant_id.eq(t)))
                                .returning(#table_ident::id)
                                .get_results::<i64>(conn)
                                .await
                        } else {
                            ::autumn_web::reexports::diesel::delete(query)
                                .returning(#table_ident::id)
                                .get_results::<i64>(conn)
                                .await
                        }
                    }
                }
            } else {
                quote! {
                    ::autumn_web::reexports::diesel::delete(#table_ident::table.filter(#table_ident::id.eq_any(chunk)))
                        .returning(#table_ident::id)
                        .get_results::<i64>(conn)
                        .await
                }
            };
            let loop_ts = quote! {
                let mut __vh_actually_deleted: ::std::collections::HashSet<i64> = ::std::collections::HashSet::new();
                for chunk in ids.chunks(#delete_chunk_size) {
                    #cc_before_delete_chunk
                    let chunk_deleted_ids = #delete_returning_expr
                        .map_err(::autumn_web::AutumnError::from)?;
                    __vh_actually_deleted.extend(chunk_deleted_ids);
                }
            };
            let filter_ts = quote! {
                __vh_deleted_records.retain(|r| __vh_actually_deleted.contains(&r.id));
            };
            (loop_ts, filter_ts)
        } else {
            let delete_expr = if config.soft_delete {
                if config.tenant_scoped {
                    quote! {
                        let query = #table_ident::table.filter(#table_ident::id.eq_any(chunk)).filter(#table_ident::deleted_at.is_null());
                        if let ::core::option::Option::Some(t) = tenant_id {
                            ::autumn_web::reexports::diesel::update(query.filter(#table_ident::tenant_id.eq(t)))
                                .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                                .execute(conn)
                                .await
                        } else {
                            ::autumn_web::reexports::diesel::update(query)
                                .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                                .execute(conn)
                                .await
                        }
                    }
                } else {
                    quote! {
                        ::autumn_web::reexports::diesel::update(#table_ident::table.filter(#table_ident::id.eq_any(chunk)).filter(#table_ident::deleted_at.is_null()))
                            .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                            .execute(conn)
                            .await
                    }
                }
            } else if config.tenant_scoped {
                quote! {
                    let query = #table_ident::table.filter(#table_ident::id.eq_any(chunk));
                    if let ::core::option::Option::Some(t) = tenant_id {
                        ::autumn_web::reexports::diesel::delete(query.filter(#table_ident::tenant_id.eq(t)))
                            .execute(conn)
                            .await
                    } else {
                        ::autumn_web::reexports::diesel::delete(query)
                            .execute(conn)
                            .await
                    }
                }
            } else {
                quote! {
                    ::autumn_web::reexports::diesel::delete(#table_ident::table.filter(#table_ident::id.eq_any(chunk)))
                        .execute(conn)
                        .await
                }
            };
            let loop_ts = quote! {
                for chunk in ids.chunks(#delete_chunk_size) {
                    #cc_before_delete_chunk
                    #delete_expr
                        .map_err(::autumn_web::AutumnError::from)?;
                }
            };
            (loop_ts, quote! {})
        };

        // Parameterized on its cascade tokens so it can be emitted twice under
        // runtime dispatch (Codex P1): a plain no-cascade form whose tx tail
        // returns `()`, and a runtime-cascade form that binds/publishes the
        // deferred broadcasts. A repository-attribute `dependent(...)` emits it
        // once with the compile-time cascade.
        let build_delete_many_body =
            |delete_many_cascade: &proc_macro2::TokenStream,
             delete_many_tx_bind: &proc_macro2::TokenStream,
             delete_many_tx_ok: &proc_macro2::TokenStream,
             delete_many_no_hooks_tail: &proc_macro2::TokenStream| {
                quote! {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    use ::autumn_web::reexports::diesel_async::AsyncConnection;
                    use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;

                    if ids.is_empty() {
                        return Ok(());
                    }

                    #tenant_id_setup
                    let mut conn = self.__autumn_acquire_conn().await?;
                    let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());

                    #delete_many_tx_bind ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            // #1740: cascade dependent actions for every parent BEFORE
                            // the bulk parent delete (empty for repos with no
                            // dependents, preserving the prior bulk codegen).
                            #delete_many_cascade
                            #vh_delete_load_before
                            #delete_loop
                            #vh_delete_filter
                            #vh_delete_write
                            #delete_many_tx_ok
                        }
                        .scope_boxed()
                    })
                    .await #delete_many_no_hooks_tail
                }
            };
        // Codex P1: with no repository-attribute `dependent(...)`, dispatch the
        // bulk cascade at run time via `Model::dependents()` — empty (blanket)
        // for a model with no dependents, so the byte-identical plain path runs
        // (tx returns `()` as before); non-empty for a model-declared
        // `#[has_many(dependent = ...)]`, so the runtime cascade runs. A
        // repository-attribute `dependent(...)` keeps its authoritative
        // compile-time cascade (precedence, mirroring `delete_by_id`).
        if config.dependents.is_empty() {
            let __plain =
                build_delete_many_body(&quote! {}, &quote! {}, &quote! { Ok(()) }, &quote! {});
            let __runtime = build_delete_many_body(
                delete_many_runtime_cascade,
                delete_many_cascade_tx_bind,
                delete_many_cascade_tx_ok,
                delete_many_cascade_no_hooks_tail,
            );
            quote! {
                use ::autumn_web::repository::AutumnDependents as _;
                let __autumn_rt_deps = #model_name::dependents();
                if __autumn_rt_deps.is_empty() {
                    #__plain
                } else {
                    #__runtime
                }
            }
        } else {
            build_delete_many_body(
                delete_many_compiletime_cascade,
                delete_many_cascade_tx_bind,
                delete_many_cascade_tx_ok,
                delete_many_cascade_no_hooks_tail,
            )
        }
    };

    let upsert_many_body = {
        // A position-scoped table's compaction trigger fires per row and only
        // sees its own pre-statement OLD position, so one multi-row upsert
        // chunk that reassigns several rows' scope can under- or over-compact
        // (#2240, same root cause already fixed for delete_many/update_many).
        // Force every upsert chunk to a single row when a position field
        // exists, skipping the bind-param-based cap entirely: a plain
        // `.min(1).max(1)` on that cap is always 1, so clippy's `min_max`
        // lint (deny-by-default) correctly flags it as dead code.
        let chunk_size_setup = if config.position.is_some() {
            quote! {
                let chunk_size: usize = 1;
            }
        } else {
            quote! {
                let cols = (&records[0]).__autumn_column_count() + #tenant_extra;
                let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
            }
        };
        let vh_upsert_write = if config.versioned {
            let vh_ins = vh_collect_ts(
                "insert",
                false,
                &quote! { r },
                None,
                model_name,
                config.ledgered,
            );
            let vh_upd = vh_collect_ts(
                "update",
                false,
                &quote! { r },
                Some(&quote! { before_rec }),
                model_name,
                config.ledgered,
            );
            vh_batch_ts(
                false,
                &quote! { conn },
                &quote! {
                    for r in &chunk_upserted {
                        if let ::core::option::Option::Some(before_rec) = __vh_before_map.get(&r.id) {
                            #vh_upd
                        } else {
                            #vh_ins
                        }
                    }
                },
            )
        } else {
            quote! {}
        };
        let vh_upsert_before_collect = if config.versioned {
            quote! {
                let __vh_before_map: ::std::collections::HashMap<i64, #model_name> =
                    existing_rows.iter().map(|r| (r.id, r.clone())).collect();
            }
        } else {
            quote! {}
        };
        let vh_upsert_lock_keys = if config.versioned {
            let table_name = table_name.clone();
            // `pg_advisory_xact_lock` is a Postgres-only function; SQLite has
            // no equivalent and would fail at runtime. Cfg-gate the advisory
            // lock to Postgres via `backend_select!` and skip it on SQLite:
            // SQLite is single-writer (a write transaction locks the whole
            // database), so the cross-connection serialization the advisory
            // lock provides on Postgres is already guaranteed there — nothing
            // to acquire (issue #1996, PR #2021).
            quote! {
                ::autumn_web::backend_select! {
                    pg => {
                        let mut __autumn_upsert_lock_ids: Vec<_> =
                            records.iter().map(|r| r.id).collect();
                        __autumn_upsert_lock_ids.sort_unstable();
                        __autumn_upsert_lock_ids.dedup();
                        if !__autumn_upsert_lock_ids.is_empty() {
                            let __autumn_upsert_lock_keys: Vec<i64> = __autumn_upsert_lock_ids
                                .iter()
                                .map(|id| {
                                    ::autumn_web::repository::repository_upsert_advisory_lock_key(
                                        #table_name,
                                        *id,
                                    )
                                })
                                .collect();
                            // One round trip for the whole batch instead of one
                            // per unique id: `pg_advisory_xact_lock` is called
                            // once per row of the unnested array, so the lock
                            // count and (via `ORDER BY t.ord`) the acquisition
                            // order are identical to the per-id loop this
                            // replaces — same technique as `pg_next_versions`'s
                            // `generate_series ... WITH ORDINALITY ... ORDER BY`
                            // batching in `crates/autumn-web/src/sync/server.rs`.
                            ::autumn_web::reexports::diesel::sql_query(
                                "SELECT pg_advisory_xact_lock(t.key) \
                                     FROM unnest($1::bigint[]) WITH ORDINALITY AS t(key, ord) \
                                     ORDER BY t.ord",
                            )
                            .bind::<::autumn_web::reexports::diesel::sql_types::Array<::autumn_web::reexports::diesel::sql_types::BigInt>, _>(
                                __autumn_upsert_lock_keys,
                            )
                            .execute(conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?;
                        }
                    },
                    sqlite => {},
                }
            }
        } else {
            quote! {}
        };

        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let tenant_id = tenant_id.as_ref();
                let mut records = records.to_vec();
                if let ::core::option::Option::Some(t) = tenant_id {
                    for record in &mut records {
                        ::autumn_web::tenancy::ModelTenantIdMeta::try_set_tenant_id(record, t);
                    }
                }
            }
        } else {
            quote! {
                let tenant_id: ::core::option::Option<::std::string::String> = ::core::option::Option::None;
                let tenant_id = tenant_id.as_ref();
                let records = records;
            }
        };

        let load_expr = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(ref t) = tenant_id {
                    ::autumn_web::maybe_for_update!(#table_ident::table
                        .filter(#table_ident::id.eq_any(&chunk_ids))
                        .filter(#table_ident::tenant_id.eq(t.clone())).select(#model_name::as_select()))

                        .load::<#model_name>(conn)
                        .await
                } else {
                    ::autumn_web::maybe_for_update!(#table_ident::table
                        .filter(#table_ident::id.eq_any(&chunk_ids)).select(#model_name::as_select()))

                        .load::<#model_name>(conn)
                        .await
                }
            }
        } else {
            quote! {
                ::autumn_web::maybe_for_update!(#table_ident::table
                    .filter(#table_ident::id.eq_any(&chunk_ids)).select(#model_name::as_select()))

                    .load::<#model_name>(conn)
                    .await
            }
        };

        let upsert_expr = quote! {
            let chunk_upserted = #model_name::__autumn_execute_upsert(
                chunk,
                tenant_id.map(|t| t.as_str()),
                conn,
            )
            .await
            .map_err(::autumn_web::AutumnError::from)?;
        };

        let size_check = if config.tenant_scoped {
            // Tenant-scoped path: a drop-triggered, tenant-scoped reconciliation
            // replacing the old coarse post-upsert size check (#1963, plus the
            // Codex P2 fail-closed follow-up).
            //
            // The versioned tenant-scoped upsert SQL is
            //   INSERT ... ON CONFLICT (id) DO UPDATE SET ..., lock_version = lock_version + 1
            //   WHERE lock_version = excluded.lock_version AND tenant_id = $t RETURNING *
            // so a row can be silently dropped for either of two reasons: a
            // tenant_id mismatch — a cross-tenant row we must not touch and must
            // stay silent about, the #1963 false positive — or a lock_version
            // mismatch, a genuine same-tenant optimistic-lock conflict that must
            // be loud (409).
            //
            // The pre-upsert per-row lock check sees only rows present in
            // `existing_rows` at load time. A row inserted by a different write
            // path — raw insert, save, save_many, another repo, none of which
            // take the `pg_advisory_xact_lock` that only versioned `upsert_many`
            // acquires — between our FOR UPDATE snapshot and the upsert is
            // invisible to it. With the size check gone, a real same-tenant lock
            // conflict on such a raced-in row returned `Ok` instead of a 409.
            //
            // The fix fails closed without reintroducing the false positive: only
            // when a drop happened do we re-select the dropped ids under the
            // current tenant scope, mirroring `load_expr`. A dropped id still
            // present under this tenant had a matching tenant_id, so the only
            // reason it was dropped is a lock_version mismatch: fail closed with
            // the same `Conflict` shape the pre-upsert detector emits. If none of
            // the dropped ids are present under this tenant, every drop was
            // cross-tenant or absent, so stay silent (`Ok`). Because it fires only
            // when a dropped id still exists under the current tenant, a
            // cross-tenant row — filtered out of this re-select by construction —
            // can never trip it.
            //
            // Gated at runtime by `has_lock`, mirroring the pre-upsert detector: a
            // non-versioned tenant-scoped model has no `lock_version`, so its drops
            // are always cross-tenant and this reconciliation never fires.
            quote! {
                if has_lock && upserted.len() != records.len() {
                    let __autumn_done: ::std::collections::HashSet<_> =
                        upserted.iter().map(|r| r.id).collect();
                    let __autumn_dropped_ids: Vec<_> = records
                        .iter()
                        .map(|r| r.id)
                        .filter(|id| !__autumn_done.contains(id))
                        .collect();
                    let __autumn_still_present: Vec<#model_name> =
                        if let ::core::option::Option::Some(ref t) = tenant_id {
                            ::autumn_web::maybe_for_update!(#table_ident::table
                                .filter(#table_ident::id.eq_any(&__autumn_dropped_ids))
                                .filter(#table_ident::tenant_id.eq(t.clone())).select(#model_name::as_select()))

                                .load::<#model_name>(conn)
                                .await
                                .map_err(::autumn_web::AutumnError::from)?
                        } else {
                            ::autumn_web::maybe_for_update!(#table_ident::table
                                .filter(#table_ident::id.eq_any(&__autumn_dropped_ids)).select(#model_name::as_select()))

                                .load::<#model_name>(conn)
                                .await
                                .map_err(::autumn_web::AutumnError::from)?
                        };
                    // NOTE: `.iter().next()` (not `.first()`) — the generated
                    // block imports `diesel_async::RunQueryDsl`, whose `first`
                    // trait method matches on the `&Vec<_>` receiver before the
                    // slice inherent `first`, which would resolve to the diesel
                    // query builder and blow up trait resolution (`LimitDsl`).
                    if let ::core::option::Option::Some(existing) = __autumn_still_present.iter().next() {
                        if let ::core::option::Option::Some(db_lock) = existing.__autumn_lock_version_actual() {
                            if let ::core::option::Option::Some(incoming) = records.iter().find(|r| r.id == existing.id) {
                                if let ::core::option::Option::Some(incoming_lock) = incoming.__autumn_lock_version_actual() {
                                    return Err(::autumn_web::AutumnError::conflict(
                                        ::autumn_web::RepositoryError::Conflict {
                                            id: existing.id,
                                            expected_version: incoming_lock,
                                            actual_version: ::core::option::Option::Some(db_lock),
                                        },
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        } else {
            quote! {
                if has_lock && upserted.len() != records.len() {
                    return Err(::autumn_web::AutumnError::conflict_msg(
                        format!(
                            "Conflict: only {} of {} records were upserted (potential lock-version/optimistic lock conflict)",
                            upserted.len(),
                            records.len()
                        )
                    ));
                }
            }
        };

        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::repository::AutumnColumnCountSpecific as _;
            use ::autumn_web::repository::AutumnColumnCountFallback as _;
            use ::autumn_web::repository::AutumnUpsertSetExt as _;
            use ::autumn_web::repository::AutumnLockVersionModelExt as _;
            use ::autumn_web::repository::AutumnUpsertExecutionExt as _;


            if records.is_empty() {
                return Ok(Vec::new());
            }

            let mut unique_ids = ::std::collections::HashSet::new();
            for record in records.iter() {
                if !unique_ids.insert(record.id) {
                    return Err(::autumn_web::AutumnError::bad_request_msg(
                        format!("Duplicate record ID detected in bulk upsert: {}", record.id)
                    ));
                }
            }

            let mut has_lock = false;
            if let ::core::option::Option::Some(first_rec) = records.first() {
                if first_rec.__autumn_lock_version_actual().is_some() {
                    has_lock = true;
                }
            }

            #tenant_id_setup
            let mut conn = self.__autumn_acquire_conn().await?;

            ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                async move {
                    let mut upserted = Vec::new();
                    #chunk_size_setup
                    #cc_serialize
                    #vh_upsert_lock_keys
                    for chunk in records.chunks(chunk_size) {
                        let chunk_ids: Vec<_> = chunk.iter().map(|r| r.id).collect();
                        let existing_rows = #load_expr
                            .map_err(::autumn_web::AutumnError::from)?;

                        if has_lock {
                            for existing in &existing_rows {
                                if let ::core::option::Option::Some(db_lock) = existing.__autumn_lock_version_actual() {
                                    if let ::core::option::Option::Some(incoming) = chunk.iter().find(|r| r.id == existing.id) {
                                        if let ::core::option::Option::Some(incoming_lock) = incoming.__autumn_lock_version_actual() {
                                            if incoming_lock != db_lock {
                                                return Err(::autumn_web::AutumnError::conflict(
                                                    ::autumn_web::RepositoryError::Conflict {
                                                        id: existing.id,
                                                        expected_version: incoming_lock,
                                                        actual_version: ::core::option::Option::Some(db_lock),
                                                    },
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        #vh_upsert_before_collect

                        #upsert_expr

                        #vh_upsert_write

                        #cc_after_upsert_chunk
                        upserted.extend(chunk_upserted);
                    }
                    #size_check
                    Ok(upserted)
                }
                .scope_boxed()
            })
            .await
        }
    };

    PlainMutateMany {
        update_many_body,
        delete_many_body,
        upsert_many_body,
    }
}
