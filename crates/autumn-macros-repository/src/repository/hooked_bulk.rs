//! Hooked bulk CRUD bodies: insert many and mutate many.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use super::config::RepoConfig;
use super::dependent::DependentCascade;
use super::history::{vh_batch_ts, vh_collect_ts};
use super::naming::generate_topic_format;

pub(super) struct HookedInsertMany {
    pub(super) save_many_body: TokenStream,
    pub(super) save_many_skip_invalid_body: TokenStream,
}

/// What [`emit_hooked_insert_many`] needs beyond [`RepoConfig`].
pub(super) struct HookedInsertManyInputs<'a> {
    /// Validation spliced ahead of one item of a bulk insert.
    pub(super) validate_item_result: &'a TokenStream,
    /// Counter-cache token: `serialize`.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache token: `after insert`.
    pub(super) cc_after_insert: &'a TokenStream,
    /// Counter-cache token: `after insert chunk`.
    pub(super) cc_after_insert_chunk: &'a TokenStream,
}

/// The bulk insert bodies of [`emit_crud_bodies_hooked`].
///
/// Clone class: this function's `SQLite` arm hand-writes the "insert one row
/// at a time, short-circuit on the first error" loop 9 times (3 in
/// `save_many_body`, 6 in `save_many_skip_invalid_body`), and its sibling
/// [`emit_plain_insert_many`] hand-writes it 6 more times -- 15 in total.
/// Diesel's `SQLite` backend has no `QueryFragment<Sqlite>` for
/// `BatchInsert<_, false>` and no multi-row `RETURNING`, so every
/// batch-insert path on every backend needs this exact fallback; it is one
/// Diesel limitation applied 15 times, not 15 decisions (introduced
/// together in `3a9b500c`, "sqlite: repository CRUD -- FOR UPDATE removal +
/// `on_conflict`/batch dialect (#1996)"). Linked, not merged, for now:
/// `sqlite_insert_fallback_loops_are_identical` in `repository/tests.rs`
/// fails the build if any of the 15 copies drifts from the first.
///
/// [`emit_crud_bodies_hooked`]: super::hooked::emit_crud_bodies_hooked
/// [`emit_plain_insert_many`]: super::plain_bulk::emit_plain_insert_many
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_hooked_insert_many(
    config: &RepoConfig,
    inputs: &HookedInsertManyInputs<'_>,
) -> HookedInsertMany {
    let HookedInsertManyInputs {
        validate_item_result,
        cc_serialize,
        cc_after_insert,
        cc_after_insert_chunk,
    } = *inputs;
    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let tenant_extra = usize::from(config.tenant_scoped);
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;

    let save_many_body = {
        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::autumn_web::__private::current_tenant_string()
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let tenant_id = tenant_id.as_ref();
            }
        } else {
            quote! {}
        };

        let insert_expr = if config.tenant_scoped {
            quote! {
                {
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
            }
        } else {
            quote! {
                {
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
        };

        let vh_create_many_in_hooks = if config.versioned {
            let collect = vh_collect_ts(
                "insert",
                true,
                &quote! { record },
                None,
                model_name,
                config.ledgered,
            );
            vh_batch_ts(
                true,
                &quote! { conn },
                &quote! {
                    for (idx, record) in chunk_inserted.iter().enumerate() {
                        let global_idx = offset + idx;
                        let ctx = &contexts_ref[global_idx];
                        #collect
                    }
                },
            )
        } else {
            quote! {}
        };

        if commit_hooks_enabled {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};
                use ::autumn_web::repository::AutumnColumnCountSpecific as _;
                use ::autumn_web::repository::AutumnColumnCountFallback as _;
                use ::autumn_web::repository::AutumnCorrelateExt as _;

                if new.is_empty() {
                    return Ok(Vec::new());
                }

                #tenant_id_setup
                Self::__autumn_register_repository_commit_hooks();

                let mut inputs = new.to_vec();
                let mut contexts = Vec::new();
                for input in &mut inputs {
                    let mut ctx = MutationContext::new(MutationOp::Create);
                    let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                        ::core::option::Option::None;
                    if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                        ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                    }
                    self.hooks.before_create(&mut ctx, input).await?;
                    contexts.push(ctx);
                }

                let mut conn = self.__autumn_acquire_conn().await?;
                let contexts_ref = &contexts;
                let (inserted_records, hook_infos, global_indices) = ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                    async move {
                        #cc_serialize
                        let mut inserted_records = Vec::new();
                        let mut hook_infos = Vec::new();
                        let mut global_indices = Vec::new();
                        let mut offset = 0;
                        let cols = (&new[0]).__autumn_column_count() + #tenant_extra;
                        let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
                        for chunk in inputs.chunks(chunk_size) {
                            let chunk_inserted = (#insert_expr)
                                .map_err(::autumn_web::AutumnError::from)?;

                            #vh_create_many_in_hooks

                            let mut hook_records = Vec::new();
                            for record in &chunk_inserted {
                                let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                                    ::core::option::Option::None;
                                if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                                    __autumn_commit_hook_discriminator =
                                        ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                                }
                                let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                                hook_records.push((__autumn_commit_hook_record, __autumn_commit_hook_discriminator));
                            }

                            let mapped_indices: Vec<usize> = (0..chunk_inserted.len()).collect();

                            for &mapped_idx in &mapped_indices {
                                global_indices.push(offset + mapped_idx);
                            }

                            let hook_inputs: Vec<_> = chunk_inserted.iter().enumerate().map(|(idx, _)| {
                                let mapped_idx = idx;
                                let global_idx = offset + mapped_idx;
                                let ctx = &contexts_ref[global_idx];
                                let (ref record_val, ref discriminator) = hook_records[idx];
                                (
                                    ctx.idempotency_key.clone(),
                                    discriminator.clone(),
                                    ctx,
                                    record_val,
                                )
                            }).collect();


                            let chunk_hook_infos = ::autumn_web::__private::enqueue_repository_commit_hooks_pending_bulk_on_conn(
                                conn,
                                Self::__autumn_repository_commit_hook_key(),
                                "create",
                                &hook_inputs,
                            )
                            .await?;

                            for (idx, info) in chunk_hook_infos.into_iter().enumerate() {
                                hook_infos.push((info.0, info.1, hook_records[idx].0.clone()));
                            }

                            #cc_after_insert_chunk
                        inserted_records.extend(chunk_inserted);
                            offset += chunk.len();
                        }
                        Ok((inserted_records, hook_infos, global_indices))
                    }
                    .scope_boxed()
                })
                .await?;

                ::core::mem::drop(conn);

                let mut __autumn_first_err: ::core::option::Option<::autumn_web::AutumnError> = ::core::option::Option::None;
                let mut __autumn_first_panic: ::core::option::Option<::std::boxed::Box<dyn ::core::any::Any + ::core::marker::Send>> = ::core::option::Option::None;

                // Run after_create hooks outside of transaction
                for (idx, record) in inserted_records.iter().enumerate() {
                    let global_idx = global_indices[idx];
                    let mut ctx = contexts[global_idx].clone();
                    let (hook_id, hook_owner, hook_record) = &hook_infos[idx];

                    let __autumn_pending_heartbeat =
                        ::autumn_web::__private::start_repository_commit_hook_pending_finalizer_heartbeat(
                            self.pool.clone(),
                            hook_id.clone(),
                            hook_owner.clone(),
                        );
                    let __autumn_after_create = ::autumn_web::__private::catch_repository_after_hook_unwind(
                        self.hooks.after_create(&mut ctx, record)
                    )
                    .await;
                    match __autumn_after_create {
                        ::core::result::Result::Ok(::core::result::Result::Ok(())) => {
                            let __autumn_finalize_result = ::autumn_web::__private::finalize_repository_commit_hook_after_hook(
                                &self.pool,
                                hook_id,
                                hook_owner,
                                &ctx,
                                hook_record,
                            )
                            .await;
                            __autumn_pending_heartbeat.cancel();
                            if let ::core::result::Result::Err(__autumn_error) = __autumn_finalize_result {
                                ::autumn_web::reexports::tracing::warn!(
                                    hook_id = %hook_id,
                                    error = %__autumn_error,
                                    "failed to finalize repository create commit hook after mutation commit; failing request closed"
                                );
                                if __autumn_first_err.is_none() {
                                    __autumn_first_err = ::core::option::Option::Some(
                                        ::autumn_web::idempotency::__cache_committed_error_response(__autumn_error)
                                    );
                                }
                            }
                        }
                        ::core::result::Result::Ok(::core::result::Result::Err(__autumn_error)) => {
                            let __autumn_error_message = __autumn_error.message();
                            ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                                &self.pool,
                                hook_id,
                                hook_owner,
                                __autumn_error_message,
                            )
                            .await;
                            __autumn_pending_heartbeat.cancel();
                            if __autumn_first_err.is_none() {
                                __autumn_first_err = ::core::option::Option::Some(
                                    ::autumn_web::idempotency::__cache_committed_error_response(__autumn_error)
                                );
                            }
                        }
                        ::core::result::Result::Err(__autumn_panic) => {
                            ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                                &self.pool,
                                hook_id,
                                hook_owner,
                                "after_create panicked",
                            )
                            .await;
                            __autumn_pending_heartbeat.cancel();
                            if __autumn_first_panic.is_none() {
                                __autumn_first_panic = ::core::option::Option::Some(__autumn_panic);
                            }
                        }
                    }
                }

                if #commit_hooks_enabled {
                    ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool);
                }

                if let ::core::option::Option::Some(err) = __autumn_first_err {
                    return ::core::result::Result::Err(err);
                }
                if let ::core::option::Option::Some(panic_val) = __autumn_first_panic {
                    ::std::panic::resume_unwind(panic_val);
                }

                Ok(inserted_records)
            }
        } else {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};
                use ::autumn_web::repository::AutumnColumnCountSpecific as _;
                use ::autumn_web::repository::AutumnColumnCountFallback as _;
                use ::autumn_web::repository::AutumnCorrelateExt as _;

                if new.is_empty() {
                    return Ok(Vec::new());
                }

                #tenant_id_setup

                let mut inputs = new.to_vec();
                let mut contexts = Vec::new();
                for input in &mut inputs {
                    let mut ctx = MutationContext::new(MutationOp::Create);
                    self.hooks.before_create(&mut ctx, input).await?;
                    contexts.push(ctx);
                }

                let mut conn = self.__autumn_acquire_conn().await?;
                let contexts_ref = &contexts;
                let inputs_ref = &inputs;
                let inserted_records = ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                    async move {
                        #cc_serialize
                        let mut inserted = Vec::new();
                        let mut offset = 0;
                        let cols = (&new[0]).__autumn_column_count() + #tenant_extra;
                        let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
                        for chunk in inputs_ref.chunks(chunk_size) {
                            let chunk_inserted = (#insert_expr)
                                .map_err(::autumn_web::AutumnError::from)?;
                            #vh_create_many_in_hooks
                            #cc_after_insert_chunk
                        inserted.extend(chunk_inserted);
                            offset += chunk.len();
                        }
                        Ok(inserted)
                    }
                    .scope_boxed()
                })
                .await?;

                ::core::mem::drop(conn);

                let mapped_indices: Vec<usize> = (0..inserted_records.len()).collect();

                let mut __autumn_first_err: ::core::option::Option<::autumn_web::AutumnError> = ::core::option::Option::None;
                // Run after_create hooks outside of transaction
                for (idx, record) in inserted_records.iter().enumerate() {
                    let orig_idx = mapped_indices[idx];
                    let mut ctx = contexts[orig_idx].clone();
                    if let ::core::result::Result::Err(err) = self.hooks.after_create(&mut ctx, record).await {
                        if __autumn_first_err.is_none() {
                            __autumn_first_err = ::core::option::Option::Some(err);
                        }
                    }
                }
                if let ::core::option::Option::Some(err) = __autumn_first_err {
                    return ::core::result::Result::Err(err);
                }

                Ok(inserted_records)
            }
        }
    };

    let save_many_skip_invalid_body = {
        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::autumn_web::__private::current_tenant_string()
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let tenant_id = tenant_id.as_ref();
            }
        } else {
            quote! {}
        };

        let insert_expr = if config.tenant_scoped {
            quote! {
                {
                    if let ::core::option::Option::Some(t) = tenant_id {
                        let values: Vec<_> = chunk.iter().map(|item| ::autumn_web::tenancy::TenantInsertable::tenant_values(item.0.clone(), t)).collect();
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
                        let values: Vec<_> = chunk.iter().map(|item| item.0.clone()).collect();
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
                    }
                }
            }
        } else {
            quote! {
                {
                    let values: Vec<_> = chunk.iter().map(|item| item.0.clone()).collect();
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
                }
            }
        };

        let row_insert_expr = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(t) = tenant_id {
                    let values = ::autumn_web::tenancy::TenantInsertable::tenant_values(item.0.clone(), t);
                    ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                        .values(values)
                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                        .await
                } else {
                    ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                        .values(item.0.clone())
                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                        .await
                }
            }
        } else {
            quote! {
                ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                    .values(item.0.clone())
                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                    .await
            }
        };

        let idempotency_setup = if commit_hooks_enabled {
            quote! {
                if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                    ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                }
            }
        } else {
            quote! {}
        };

        let register_commit_hooks = if commit_hooks_enabled {
            quote! { Self::__autumn_register_repository_commit_hooks(); }
        } else {
            quote! {}
        };

        let skip_invalid_impl = if commit_hooks_enabled {
            quote! {
                if valid_items.is_empty() {
                    return Ok((successes, failures));
                }
                let cols = (&valid_items[0].0).__autumn_column_count() + #tenant_extra;
                let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
                let mut offset = 0;
                for chunk in valid_items.chunks(chunk_size) {
                    let batch_res = ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let chunk_inserted = (#insert_expr)
                                .map_err(::autumn_web::AutumnError::from)?;

                            let mut hook_records = Vec::new();
                            for record in &chunk_inserted {
                                let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                                    ::core::option::Option::None;
                                if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                                    __autumn_commit_hook_discriminator =
                                        ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                                }
                                let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                                hook_records.push((__autumn_commit_hook_record, __autumn_commit_hook_discriminator));
                            }

                            let mapped_indices: Vec<usize> = (0..chunk_inserted.len()).collect();

                            let hook_inputs: Vec<_> = chunk_inserted.iter().enumerate().map(|(idx, _)| {
                                let mapped_idx = idx;
                                let ctx = &chunk[mapped_idx].1;
                                let (ref record_val, ref discriminator) = hook_records[idx];
                                (
                                    ctx.idempotency_key.clone(),
                                    discriminator.clone(),
                                    ctx,
                                    record_val,
                                )
                            }).collect();

                            let chunk_hook_infos = ::autumn_web::__private::enqueue_repository_commit_hooks_pending_bulk_on_conn(
                                conn,
                                Self::__autumn_repository_commit_hook_key(),
                                "create",
                                &hook_inputs,
                            )
                            .await?;

                            let mut hook_infos = Vec::new();
                            for (idx, info) in chunk_hook_infos.into_iter().enumerate() {
                                hook_infos.push((info.0, info.1, hook_records[idx].0.clone()));
                            }

                            #cc_after_insert_chunk
                            Ok((chunk_inserted, hook_infos, mapped_indices))
                        }
                        .scope_boxed()
                    })
                    .await;

                    match batch_res {
                        Ok((inserted_chunk, hook_infos, mapped_indices)) => {
                            for (idx, record) in inserted_chunk.into_iter().enumerate() {
                                let mapped_idx = mapped_indices[idx];
                                let mut ctx = chunk[mapped_idx].1.clone();
                                let (hook_id, hook_owner, hook_record) = &hook_infos[idx];


                                let __autumn_pending_heartbeat =
                                    ::autumn_web::__private::start_repository_commit_hook_pending_finalizer_heartbeat(
                                        self.pool.clone(),
                                        hook_id.clone(),
                                        hook_owner.clone(),
                                    );
                                let __autumn_after_create = ::autumn_web::__private::catch_repository_after_hook_unwind(
                                    self.hooks.after_create(&mut ctx, &record)
                                )
                                .await;

                                match __autumn_after_create {
                                    ::core::result::Result::Ok(::core::result::Result::Ok(())) => {
                                        let __autumn_finalize_result = ::autumn_web::__private::finalize_repository_commit_hook_after_hook(
                                            &self.pool,
                                            hook_id,
                                            hook_owner,
                                            &ctx,
                                            hook_record,
                                        )
                                        .await;
                                        __autumn_pending_heartbeat.cancel();
                                        if let ::core::result::Result::Err(__autumn_error) = __autumn_finalize_result {
                                            ::autumn_web::reexports::tracing::warn!(
                                                hook_id = %hook_id,
                                                error = %__autumn_error,
                                                "failed to finalize repository create commit hook after mutation commit"
                                            );
                                            failures.push((chunk[mapped_idx].2, __autumn_error));
                                        } else {
                                            successes.push(record);
                                        }
                                    }
                                    ::core::result::Result::Ok(::core::result::Result::Err(__autumn_error)) => {
                                        let __autumn_error_message = __autumn_error.message();
                                        ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                                            &self.pool,
                                            hook_id,
                                            hook_owner,
                                            __autumn_error_message,
                                        )
                                        .await;
                                        __autumn_pending_heartbeat.cancel();
                                        ::autumn_web::reexports::tracing::warn!(
                                            hook_id = %hook_id,
                                            error = %__autumn_error,
                                            "after_create hook failed during skip-invalid inserts"
                                        );
                                        failures.push((chunk[mapped_idx].2, __autumn_error));
                                    }
                                    ::core::result::Result::Err(__autumn_panic) => {
                                        ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                                            &self.pool,
                                            hook_id,
                                            hook_owner,
                                            "after_create panicked",
                                        )
                                        .await;
                                        __autumn_pending_heartbeat.cancel();
                                        ::autumn_web::reexports::tracing::warn!(
                                            hook_id = %hook_id,
                                            "after_create hook panicked during skip-invalid inserts"
                                        );
                                        failures.push((chunk[mapped_idx].2, ::autumn_web::AutumnError::internal_server_error_msg("after_create hook panicked")));
                                    }
                                }
                            }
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

                            for item in chunk {
                                let row_res = ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                                    async move {
                                        #cc_serialize
                                        let record = #row_insert_expr
                                            .map_err(::autumn_web::AutumnError::from)?;

                                        let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                                            ::core::option::Option::None;
                                        if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                                            __autumn_commit_hook_discriminator =
                                                ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                                        }
                                        let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                                        let __autumn_hook_info = ::autumn_web::__private::enqueue_repository_commit_hook_pending_on_conn(
                                            conn,
                                            Self::__autumn_repository_commit_hook_key(),
                                            "create",
                                            item.1.idempotency_key.as_deref(),
                                            __autumn_commit_hook_discriminator.as_deref(),
                                            &item.1,
                                            &__autumn_commit_hook_record,
                                        )
                                        .await?;

                                        #cc_after_insert
                                        Ok((record, __autumn_hook_info.0, __autumn_hook_info.1, __autumn_commit_hook_record))
                                    }
                                    .scope_boxed()
                                })
                                .await;

                                match row_res {
                                    Ok((record, hook_id, hook_owner, hook_record)) => {
                                        let mut ctx = item.1.clone();
                                        let __autumn_pending_heartbeat =
                                            ::autumn_web::__private::start_repository_commit_hook_pending_finalizer_heartbeat(
                                                self.pool.clone(),
                                                hook_id.clone(),
                                                hook_owner.clone(),
                                            );
                                        let __autumn_after_create = ::autumn_web::__private::catch_repository_after_hook_unwind(
                                            self.hooks.after_create(&mut ctx, &record)
                                        )
                                        .await;

                                        match __autumn_after_create {
                                            ::core::result::Result::Ok(::core::result::Result::Ok(())) => {
                                                let __autumn_finalize_result = ::autumn_web::__private::finalize_repository_commit_hook_after_hook(
                                                    &self.pool,
                                                    &hook_id,
                                                    &hook_owner,
                                                    &ctx,
                                                    &hook_record,
                                                )
                                                .await;
                                                __autumn_pending_heartbeat.cancel();
                                                if let ::core::result::Result::Err(__autumn_error) = __autumn_finalize_result {
                                                    ::autumn_web::reexports::tracing::warn!(
                                                        hook_id = %hook_id,
                                                        error = %__autumn_error,
                                                        "failed to finalize repository create commit hook after mutation commit"
                                                    );
                                                    failures.push((item.2, __autumn_error));
                                                } else {
                                                    successes.push(record);
                                                }
                                            }
                                            ::core::result::Result::Ok(::core::result::Result::Err(__autumn_error)) => {
                                                let __autumn_error_message = __autumn_error.message();
                                                ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                                                    &self.pool,
                                                    &hook_id,
                                                    &hook_owner,
                                                    __autumn_error_message,
                                                )
                                                .await;
                                                __autumn_pending_heartbeat.cancel();
                                                ::autumn_web::reexports::tracing::warn!(
                                                    hook_id = %hook_id,
                                                    error = %__autumn_error,
                                                    "after_create hook failed during skip-invalid inserts"
                                                );
                                                failures.push((item.2, __autumn_error));
                                            }
                                            ::core::result::Result::Err(__autumn_panic) => {
                                                ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                                                    &self.pool,
                                                    &hook_id,
                                                    &hook_owner,
                                                    "after_create panicked",
                                                )
                                                .await;
                                                __autumn_pending_heartbeat.cancel();
                                                ::autumn_web::reexports::tracing::warn!(
                                                    hook_id = %hook_id,
                                                    "after_create hook panicked during skip-invalid inserts"
                                                );
                                                failures.push((item.2, ::autumn_web::AutumnError::internal_server_error_msg("after_create hook panicked")));
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        failures.push((item.2, err));
                                    }
                                }
                            }
                        }
                    }
                    offset += chunk.len();
                }

                ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool);
            }
        } else {
            quote! {
                if valid_items.is_empty() {
                    return Ok((successes, failures));
                }
                let cols = (&valid_items[0].0).__autumn_column_count() + #tenant_extra;
                let chunk_size = if cols == 0 { 1000 } else { (::autumn_web::repository::MAX_BIND_PARAMS / cols).min(1000).max(1) };
                for chunk in valid_items.chunks(chunk_size) {
                    let batch_res = ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let chunk_inserted = (#insert_expr)
                                .map_err(::autumn_web::AutumnError::from)?;
                            #cc_after_insert_chunk
                            Ok(chunk_inserted)
                        }
                        .scope_boxed()
                    })
                    .await;

                    match batch_res {
                        Ok(inserted_chunk) => {
                            let mapped_indices: Vec<usize> = (0..inserted_chunk.len()).collect();

                            for (idx, record) in inserted_chunk.into_iter().enumerate() {
                                let mapped_idx = mapped_indices[idx];
                                let mut ctx = chunk[mapped_idx].1.clone();
                                let __autumn_after_create = ::autumn_web::__private::catch_repository_after_hook_unwind(
                                    self.hooks.after_create(&mut ctx, &record)
                                )
                                .await;
                                match __autumn_after_create {
                                    ::core::result::Result::Ok(::core::result::Result::Ok(())) => {
                                        successes.push(record);
                                    }
                                    ::core::result::Result::Ok(::core::result::Result::Err(err)) => {
                                        ::autumn_web::reexports::tracing::warn!(
                                            error = %err,
                                            "after_create hook failed during skip-invalid inserts"
                                        );
                                        failures.push((chunk[mapped_idx].2, err));
                                    }
                                    ::core::result::Result::Err(_panic) => {
                                        ::autumn_web::reexports::tracing::warn!(
                                            "after_create hook panicked during skip-invalid inserts"
                                        );
                                        failures.push((chunk[mapped_idx].2, ::autumn_web::AutumnError::internal_server_error_msg("after_create hook panicked")));
                                    }
                                }
                            }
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

                            for item in chunk {
                                let row_res = ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                                    async move {
                                        #cc_serialize
                                        let record = #row_insert_expr
                                            .map_err(::autumn_web::AutumnError::from)?;
                                        #cc_after_insert
                                        Ok(record)
                                    }
                                    .scope_boxed()
                                })
                                .await;

                                match row_res {
                                    Ok(record) => {
                                        let mut ctx = item.1.clone();
                                        let __autumn_after_create = ::autumn_web::__private::catch_repository_after_hook_unwind(
                                            self.hooks.after_create(&mut ctx, &record)
                                        )
                                        .await;
                                        match __autumn_after_create {
                                            ::core::result::Result::Ok(::core::result::Result::Ok(())) => {
                                                successes.push(record);
                                            }
                                            ::core::result::Result::Ok(::core::result::Result::Err(err)) => {
                                                ::autumn_web::reexports::tracing::warn!(
                                                    error = %err,
                                                    "after_create hook failed during skip-invalid inserts"
                                                );
                                                failures.push((item.2, err));
                                            }
                                            ::core::result::Result::Err(_panic) => {
                                                ::autumn_web::reexports::tracing::warn!(
                                                    "after_create hook panicked during skip-invalid inserts"
                                                );
                                                failures.push((item.2, ::autumn_web::AutumnError::internal_server_error_msg("after_create hook panicked")));
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        failures.push((item.2, err));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };

        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};
            use ::autumn_web::repository::AutumnColumnCountSpecific as _;
            use ::autumn_web::repository::AutumnColumnCountFallback as _;

            if new.is_empty() {
                return Ok((Vec::new(), Vec::new()));
            }

            #tenant_id_setup
            #register_commit_hooks

            let mut conn = self.__autumn_acquire_conn().await?;
            let mut successes = Vec::new();
            let mut failures = Vec::new();

            // 1. Run the model's `#[validate]` rules, then before_create,
            //    sequentially. A row either side rejects is reported by
            //    index and skipped — the method's partial-success contract.
            let mut valid_items = Vec::new();
            for (idx, original_item) in new.iter().enumerate() {
                let mut item = original_item.clone();
                // #2586: model rules first, so a hook never sees a row the
                // model would refuse.
                if let ::core::result::Result::Err(err) = #validate_item_result {
                    failures.push((idx, err));
                    continue;
                }
                let mut ctx = MutationContext::new(MutationOp::Create);
                #idempotency_setup
                match self.hooks.before_create(&mut ctx, &mut item).await {
                    Ok(()) => {
                        valid_items.push((item, ctx, idx));
                    }
                    Err(err) => {
                        failures.push((idx, err));
                    }
                }
            }

            // 2. Insert valid items in chunks
            #skip_invalid_impl

            Ok((successes, failures))
        }
    };

    HookedInsertMany {
        save_many_body,
        save_many_skip_invalid_body,
    }
}

#[allow(clippy::struct_field_names)]
pub(super) struct HookedMutateMany {
    pub(super) update_many_body: TokenStream,
    pub(super) delete_many_body: TokenStream,
    pub(super) upsert_many_body: TokenStream,
}

/// What [`emit_hooked_mutate_many`] needs beyond [`RepoConfig`].
pub(super) struct HookedMutateManyInputs<'a> {
    /// The `dependent(...)` cascade arms the delete-many body splices in.
    pub(super) cascade: &'a DependentCascade,
    /// Counter-cache token: `serialize`.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache token: `capture many`.
    pub(super) cc_capture_many: &'a TokenStream,
    /// Counter-cache token: `after update chunk`.
    pub(super) cc_after_update_chunk: &'a TokenStream,
    /// Counter-cache token: `before delete chunk`.
    pub(super) cc_before_delete_chunk: &'a TokenStream,
}

/// The bulk update, delete and upsert bodies of [`emit_crud_bodies_hooked`].
///
/// `Err` carries the `compile_error!` a bad `broadcast_topic` produces on the
/// delete-many cascade, which the caller returns as its whole expansion.
///
/// [`emit_crud_bodies_hooked`]: super::hooked::emit_crud_bodies_hooked
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_hooked_mutate_many(
    config: &RepoConfig,
    inputs: &HookedMutateManyInputs<'_>,
) -> Result<HookedMutateMany, TokenStream> {
    let HookedMutateManyInputs {
        cascade,
        cc_serialize,
        cc_capture_many,
        cc_after_update_chunk,
        cc_before_delete_chunk,
    } = *inputs;
    let DependentCascade {
        delete_many_compiletime_probe,
        delete_many_runtime_probe,
        delete_many_compiletime_mutating,
        delete_many_runtime_mutating,
        delete_many_cascade_tx_bind,
        delete_many_cascade_tx_ok,
        delete_many_cascade_post_publish,
        ..
    } = cascade;
    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;

    let update_many_body = {
        let draft_ext_trait = format_ident!("{}DraftExt", model_name);

        // `current_rows[i]` is the row before `chunk_updated[i - offset]`.
        let vh_update_many_in_hooks = if config.versioned {
            let collect = vh_collect_ts(
                "update",
                true,
                &quote! { record },
                Some(&quote! { current_rows[global_idx] }),
                model_name,
                config.ledgered,
            );
            vh_batch_ts(
                true,
                &quote! { conn },
                &quote! {
                    for (idx, record) in chunk_updated.iter().enumerate() {
                        let global_idx = offset + idx;
                        let ctx = &contexts[global_idx];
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
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let tenant_id = tenant_id.as_ref();
            }
        } else {
            quote! {}
        };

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

        let tenant_assign = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(t) = tenant_id {
                    draft.after.tenant_id = ::core::convert::From::from(t.as_str());
                }
            }
        } else {
            quote! {}
        };

        let update_expr = if config.tenant_scoped {
            quote! {
                if let ::core::option::Option::Some(t) = tenant_id {
                    ::autumn_web::reexports::diesel::update(update_target.filter(#table_ident::tenant_id.eq(t)))
                        .set(proposed)
                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                        .await
                } else {
                    ::autumn_web::reexports::diesel::update(update_target)
                        .set(proposed)
                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                        .await
                }
            }
        } else {
            quote! {
                ::autumn_web::reexports::diesel::update(update_target)
                    .set(proposed)
                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                    .await
            }
        };

        let idempotency_setup = if commit_hooks_enabled {
            quote! {
                if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                    ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                }
            }
        } else {
            quote! {}
        };

        let commit_hooks_enqueue_block = if commit_hooks_enabled {
            if config.broadcasts {
                let base_topic_expr = match generate_topic_format(
                    config
                        .broadcast_topic
                        .as_deref()
                        .unwrap_or(&config.table_name),
                    &quote! { __record_ref },
                ) {
                    Ok(expr) => expr,
                    Err(err) => {
                        let compile_err = err.to_compile_error();
                        return Err(quote! { #compile_err });
                    }
                };

                let topic_expr = if config.tenant_scoped {
                    quote! { ::autumn_web::tenancy::scoped_topic(&__record_ref.tenant_id, #base_topic_expr) }
                } else {
                    base_topic_expr
                };

                let prev_id_expr_bulk = if let Some(ref render_path) = config.broadcast_render {
                    quote! { ::autumn_web::htmx::extract_html_id(&{#render_path(__record_ref)}.into_string()) }
                } else {
                    quote! { ::core::option::Option::Some(<#model_name as ::autumn_web::live::LiveFragment>::dom_id(__record_ref)) }
                };

                quote! {
                    let mut hook_records = Vec::new();
                    for record in &chunk_updated {
                        let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                            ::core::option::Option::None;
                        if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                            __autumn_commit_hook_discriminator =
                                ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                        }
                        let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                        hook_records.push((__autumn_commit_hook_record, __autumn_commit_hook_discriminator));
                    }

                    let mut serialized_contexts = Vec::new();
                    let mut chunk_previous_topics = Vec::new();
                    let mut chunk_previous_ids = Vec::new();
                    for (idx, _record) in chunk_updated.iter().enumerate() {
                        let global_idx = offset + idx;
                        let ctx = &contexts[global_idx];
                        let mut ctx_val = ::autumn_web::reexports::serde_json::to_value(ctx)
                            .map_err(|e| ::autumn_web::AutumnError::internal_server_error_msg(format!("serialize context: {e}")))?;

                        let __record_val = &current_rows[global_idx];
                        let __record_ref = __record_val;
                        let __prev_topic = #topic_expr;
                        chunk_previous_topics.push(::core::option::Option::Some(__prev_topic.clone()));

                        let __prev_id = #prev_id_expr_bulk;
                        chunk_previous_ids.push(__prev_id.clone());

                        if let ::core::option::Option::Some(__prev_id_val) = __prev_id {
                            if let ::core::option::Option::Some(__map) = ctx_val.as_object_mut() {
                                __map.insert(
                                    "__autumn_previous_id".to_string(),
                                    ::autumn_web::reexports::serde_json::Value::String(__prev_id_val),
                                );
                            }
                        }

                        if let ::core::option::Option::Some(__map) = ctx_val.as_object_mut() {
                            __map.insert(
                                "__autumn_previous_topic".to_string(),
                                ::autumn_web::reexports::serde_json::Value::String(__prev_topic),
                            );
                        }
                        serialized_contexts.push(ctx_val);
                    }

                    let hook_inputs: Vec<_> = chunk_updated.iter().enumerate().map(|(idx, _)| {
                        let global_idx = offset + idx;
                        let (ref record_val, ref discriminator) = hook_records[idx];
                        (
                            contexts[global_idx].idempotency_key.clone(),
                            discriminator.clone(),
                            &serialized_contexts[idx],
                            record_val,
                        )
                    }).collect();

                    let chunk_hook_infos = ::autumn_web::__private::enqueue_repository_commit_hooks_pending_bulk_on_conn(
                        conn,
                        Self::__autumn_repository_commit_hook_key(),
                        "update",
                        &hook_inputs,
                    )
                    .await?;

                    for (idx, info) in chunk_hook_infos.into_iter().enumerate() {
                        hook_infos.push((
                            info.0,
                            info.1,
                            hook_records[idx].0.clone(),
                            chunk_previous_topics[idx].clone(),
                            chunk_previous_ids[idx].clone(),
                        ));
                    }
                }
            } else {
                quote! {
                    let mut hook_records = Vec::new();
                    for record in &chunk_updated {
                        let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                            ::core::option::Option::None;
                        if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                            __autumn_commit_hook_discriminator =
                                ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                        }
                        let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                        hook_records.push((__autumn_commit_hook_record, __autumn_commit_hook_discriminator));
                    }

                    let hook_inputs: Vec<_> = chunk_updated.iter().enumerate().map(|(idx, _)| {
                        let global_idx = offset + idx;
                        let ctx = &contexts[global_idx];
                        let (ref record_val, ref discriminator) = hook_records[idx];
                        (
                            ctx.idempotency_key.clone(),
                            discriminator.clone(),
                            ctx,
                            record_val,
                        )
                    }).collect();

                    let chunk_hook_infos = ::autumn_web::__private::enqueue_repository_commit_hooks_pending_bulk_on_conn(
                        conn,
                        Self::__autumn_repository_commit_hook_key(),
                        "update",
                        &hook_inputs,
                    )
                    .await?;

                    for (idx, info) in chunk_hook_infos.into_iter().enumerate() {
                        hook_infos.push((
                            info.0,
                            info.1,
                            hook_records[idx].0.clone(),
                            ::core::option::Option::None,
                            ::core::option::Option::None,
                        ));
                    }
                }
            }
        } else {
            quote! {}
        };

        let after_update_hook_block = if commit_hooks_enabled {
            let finalize_setup = if config.broadcasts {
                quote! {
                    let mut __autumn_finalized_ctx_val = ::autumn_web::reexports::serde_json::to_value(&ctx)
                        .map_err(|e| ::autumn_web::AutumnError::internal_server_error_msg(format!("serialize finalized context: {e}")))?;
                    if let ::core::option::Option::Some(__prev_topic) = __autumn_previous_topic {
                        if let ::core::option::Option::Some(__map) = __autumn_finalized_ctx_val.as_object_mut() {
                            __map.insert(
                                "__autumn_previous_topic".to_string(),
                                ::autumn_web::reexports::serde_json::Value::String(__prev_topic.clone()),
                            );
                        }
                    }
                    if let ::core::option::Option::Some(__prev_id) = __autumn_previous_id {
                        if let ::core::option::Option::Some(__map) = __autumn_finalized_ctx_val.as_object_mut() {
                            __map.insert(
                                "__autumn_previous_id".to_string(),
                                ::autumn_web::reexports::serde_json::Value::String(__prev_id.clone()),
                            );
                        }
                    }
                }
            } else {
                quote! {}
            };
            let finalize_ref = if config.broadcasts {
                quote! { &__autumn_finalized_ctx_val }
            } else {
                quote! { &ctx }
            };

            quote! {
                let (hook_id, hook_owner, hook_record, __autumn_previous_topic, __autumn_previous_id) = &hook_infos[idx];
                let __autumn_pending_heartbeat =
                    ::autumn_web::__private::start_repository_commit_hook_pending_finalizer_heartbeat(
                        self.pool.clone(),
                        hook_id.clone(),
                        hook_owner.clone(),
                    );
                let __autumn_after_update = ::autumn_web::__private::catch_repository_after_hook_unwind(
                    self.hooks.after_update(&mut ctx, record)
                )
                .await;

                match __autumn_after_update {
                    ::core::result::Result::Ok(::core::result::Result::Ok(())) => {
                        #finalize_setup
                        let __autumn_finalize_result = ::autumn_web::__private::finalize_repository_commit_hook_after_hook(
                            &self.pool,
                            hook_id,
                            hook_owner,
                            #finalize_ref,
                            hook_record,
                        )
                        .await;
                        __autumn_pending_heartbeat.cancel();
                        if let ::core::result::Result::Err(__autumn_error) = __autumn_finalize_result {
                            ::autumn_web::reexports::tracing::warn!(
                                hook_id = %hook_id,
                                error = %__autumn_error,
                                "failed to finalize repository update commit hook after mutation commit; failing request closed"
                            );
                            if __autumn_first_err.is_none() {
                                __autumn_first_err = ::core::option::Option::Some(
                                    ::autumn_web::idempotency::__cache_committed_error_response(__autumn_error)
                                );
                            }
                        }
                    }
                    ::core::result::Result::Ok(::core::result::Result::Err(__autumn_error)) => {
                        let __autumn_error_message = __autumn_error.message();
                        ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                            &self.pool,
                            hook_id,
                            hook_owner,
                            __autumn_error_message,
                        )
                        .await;
                        __autumn_pending_heartbeat.cancel();
                        if __autumn_first_err.is_none() {
                            __autumn_first_err = ::core::option::Option::Some(
                                ::autumn_web::idempotency::__cache_committed_error_response(__autumn_error)
                            );
                        }
                    }
                    ::core::result::Result::Err(__autumn_panic) => {
                        ::autumn_web::__private::mark_repository_commit_hook_after_hook_failed(
                            &self.pool,
                            hook_id,
                            hook_owner,
                            "after_update panicked",
                        )
                        .await;
                        __autumn_pending_heartbeat.cancel();
                        if __autumn_first_panic.is_none() {
                            __autumn_first_panic = ::core::option::Option::Some(__autumn_panic);
                        }
                    }
                }
            }
        } else {
            quote! {
                let __autumn_after_update = ::autumn_web::__private::catch_repository_after_hook_unwind(
                    self.hooks.after_update(&mut ctx, record)
                )
                .await;
                match __autumn_after_update {
                    ::core::result::Result::Ok(::core::result::Result::Ok(())) => {}
                    ::core::result::Result::Ok(::core::result::Result::Err(__autumn_error)) => {
                        if __autumn_first_err.is_none() {
                            __autumn_first_err = ::core::option::Option::Some(__autumn_error);
                        }
                    }
                    ::core::result::Result::Err(__autumn_panic) => {
                        if __autumn_first_panic.is_none() {
                            __autumn_first_panic = ::core::option::Option::Some(__autumn_panic);
                        }
                    }
                }
            }
        };

        let kick_dispatcher_block = if commit_hooks_enabled {
            quote! {
                ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool);
            }
        } else {
            quote! {}
        };

        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks, UpdateDraft};
            use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};

            if ids.is_empty() {
                return Ok(Vec::new());
            }

            #tenant_id_setup
            let mut conn = self.__autumn_acquire_conn().await?;
            let (updated_records, contexts, hook_infos) = ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                async move {
                    #cc_capture_many
                    let mut current_rows = Vec::new();
                    for chunk in ids.chunks(1000) {
                        let load_query = #table_ident::table.filter(#table_ident::id.eq_any(chunk))
                            .order(#table_ident::id.asc());
                        let chunk_rows = #load_expr
                            .map_err(::autumn_web::AutumnError::from)?;
                        current_rows.extend(chunk_rows);
                    }

                    // Optimistic concurrency version check
                    if let ::core::option::Option::Some(expected_version) =
                        changes.__autumn_lock_version_expected()
                    {
                        for current in &current_rows {
                            if let ::core::option::Option::Some(actual_version) =
                                current.__autumn_lock_version_actual()
                            {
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
                    }

                    let mut proposed_rows = Vec::new();
                    let mut contexts = Vec::new();
                    for current in &current_rows {
                        let mut ctx = MutationContext::new(MutationOp::Update);
                        #idempotency_setup

                        let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(current, changes)?;
                        #tenant_assign
                        self.hooks.before_update(&mut ctx, &mut draft).await?;
                        #tenant_assign

                        proposed_rows.push(draft.into_after());
                        contexts.push(ctx);
                    }

                    let mut updated_records = Vec::new();
                    let mut hook_infos: ::std::vec::Vec<(::std::string::String, ::std::string::String, ::serde_json::Value, ::core::option::Option<::std::string::String>, ::core::option::Option<::std::string::String>)> = ::std::vec::Vec::new();
                    let mut offset = 0;
                    for chunk in proposed_rows.chunks(1000) {
                        let mut chunk_updated = Vec::new();
                        // Owned via `.clone()`, not the borrowed `proposed`: an
                        // `#[encrypted]` column routes through diesel's
                        // `serialize_as`, which consumes the value, so diesel
                        // implements `AsChangeset` only for the owned model. A
                        // borrow here failed to compile any hooks-enabled or
                        // `broadcasts = true` repository over a model with an
                        // encrypted column. The single-record hooks paths clone
                        // for the same reason, and cloning suits plain models too.
                        for proposed in chunk {
                            let update_target = #table_ident::table.find(proposed.id);
                            let proposed = ::core::clone::Clone::clone(proposed);
                            let updated = #update_expr
                                .map_err(::autumn_web::AutumnError::from)?;
                            chunk_updated.push(updated);
                        }

                        #vh_update_many_in_hooks

                        #commit_hooks_enqueue_block

                        #cc_after_update_chunk
                        updated_records.extend(chunk_updated);
                        offset += chunk.len();
                    }

                    Ok((updated_records, contexts, hook_infos))
                }
                .scope_boxed()
            })
            .await?;

            ::core::mem::drop(conn);

            let mut __autumn_first_err: ::core::option::Option<::autumn_web::AutumnError> = ::core::option::Option::None;
            let mut __autumn_first_panic: ::core::option::Option<::std::boxed::Box<dyn ::core::any::Any + ::core::marker::Send>> = ::core::option::Option::None;

            // Run after_update hooks outside of transaction
            for (idx, record) in updated_records.iter().enumerate() {
                let mut ctx = contexts[idx].clone();

                #after_update_hook_block
            }

            #kick_dispatcher_block

            if let ::core::option::Option::Some(err) = __autumn_first_err {
                return ::core::result::Result::Err(err);
            }
            if let ::core::option::Option::Some(panic_val) = __autumn_first_panic {
                ::std::panic::resume_unwind(panic_val);
            }

            Ok(updated_records)
        }
    };

    let delete_many_body = {
        // The position insert-assign trigger takes its advisory lock, but the
        // delete and soft-delete-compact triggers fire once per row, each
        // computing its shift from that row's own `OLD.position`. A single
        // multi-row `DELETE ... WHERE id = ANY(chunk)`, or the soft-delete
        // `UPDATE ... SET deleted_at = ...`, removes several rows from the same
        // scope in one statement; their row-level triggers do not see each
        // other's removals, so the relative shifts can under- or over-compact
        // and leave a gap or a duplicate rank. Forcing chunk size to 1 when a
        // position field exists makes every chunk single-row, so each trigger
        // firing sees a settled table and the single-row-safe compaction logic
        // stays correct (#1358).
        let delete_chunk_size: usize = if config.position.is_some() { 1 } else { 1000 };
        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let tenant_id = tenant_id.as_ref();
            }
        } else {
            quote! {}
        };

        let load_expr = if config.tenant_scoped {
            if config.soft_delete {
                quote! {
                    if let ::core::option::Option::Some(t) = tenant_id {
                        ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).filter(#table_ident::deleted_at.is_null()).select(#model_name::as_select())).load::<#model_name>(conn).await
                    } else {
                        ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::deleted_at.is_null()).select(#model_name::as_select())).load::<#model_name>(conn).await
                    }
                }
            } else {
                quote! {
                    if let ::core::option::Option::Some(t) = tenant_id {
                        ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).load::<#model_name>(conn).await
                    } else {
                        ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).load::<#model_name>(conn).await
                    }
                }
            }
        } else {
            if config.soft_delete {
                quote! {
                    ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::deleted_at.is_null()).select(#model_name::as_select())).load::<#model_name>(conn).await
                }
            } else {
                quote! {
                    ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).load::<#model_name>(conn).await
                }
            }
        };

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
        } else {
            if config.tenant_scoped {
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
            }
        };

        let delete_returning_expr = if config.soft_delete {
            if config.tenant_scoped {
                // Braces required: this fragment is assigned with
                // `let chunk_deleted_ids = #delete_returning_expr` in the
                // versioned path, so the leading `let query` must be inside
                // a block expression.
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
        } else {
            if config.tenant_scoped {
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
            }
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

        let delete_execution = if config.versioned {
            quote! {
                let mut __vh_actually_deleted: ::std::collections::HashSet<i64> = ::std::collections::HashSet::new();
                for chunk in ids.chunks(#delete_chunk_size) {
                    #cc_before_delete_chunk
                    let chunk_deleted_ids = #delete_returning_expr
                        .map_err(::autumn_web::AutumnError::from)?;
                    __vh_actually_deleted.extend(chunk_deleted_ids);
                }
                let mut __vh_deleted_records = current_rows.clone();
                __vh_deleted_records.retain(|r| __vh_actually_deleted.contains(&r.id));
                #vh_delete_write
            }
        } else {
            quote! {
                for chunk in ids.chunks(#delete_chunk_size) {
                    #cc_before_delete_chunk
                    #delete_expr
                        .map_err(::autumn_web::AutumnError::from)?;
                }
            }
        };

        let idempotency_setup = if commit_hooks_enabled {
            quote! {
                if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                    ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                }
            }
        } else {
            quote! {}
        };

        // The hook loop over the batch, given the tokens that mark each root.
        // A row's commit hook is queued with the others of its chunk in one
        // `INSERT`, not one for each row. A chunk's rows are written after its
        // `before_delete` hooks ran, and before the cascade queues its own.
        let before_delete_loop = |root_mark: &proc_macro2::TokenStream| {
            if commit_hooks_enabled {
                quote! {
                    for __autumn_chunk in current_rows.chunks(1000) {
                        let mut __autumn_queued = ::std::vec::Vec::with_capacity(__autumn_chunk.len());
                        for record in __autumn_chunk {
                            let mut ctx = MutationContext::new(MutationOp::Delete);
                            #idempotency_setup
                            self.hooks.before_delete(&mut ctx, record).await?;
                            let __autumn_commit_hook_discriminator = self
                                .idempotency
                                .as_ref()
                                .map(|__autumn_idempotency| __autumn_idempotency.next_mutation_discriminator());
                            let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                            __autumn_queued.push((ctx, __autumn_commit_hook_discriminator, __autumn_commit_hook_record));
                            #root_mark
                        }
                        let __autumn_queued: ::std::vec::Vec<_> = __autumn_queued
                            .iter()
                            .map(|(ctx, discriminator, record)| {
                                (ctx.idempotency_key.clone(), discriminator.clone(), ctx, record)
                            })
                            .collect();
                        ::autumn_web::__private::enqueue_repository_commit_hooks_bulk_on_conn(
                            conn,
                            Self::__autumn_repository_commit_hook_key(),
                            "delete",
                            &__autumn_queued,
                        )
                        .await?;
                    }
                }
            } else {
                quote! {
                    for record in &current_rows {
                        let mut ctx = MutationContext::new(MutationOp::Delete);
                        self.hooks.before_delete(&mut ctx, record).await?;
                        #root_mark
                    }
                }
            }
        };

        let kick_dispatcher = if commit_hooks_enabled {
            quote! {
                ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool);
            }
        } else {
            quote! {}
        };

        // The bulk delete body is parameterized on its cascade tokens so it
        // can be emitted twice under runtime dispatch (Codex P1): a plain
        // no-cascade form (tx returns `()`) and a runtime-cascade form (tx
        // returns the deferred broadcasts). A repository-attribute
        // `dependent(...)` instead emits it once with the compile-time cascade.
        let build_delete_many_body =
            |delete_many_probe: &proc_macro2::TokenStream,
             delete_many_mutating: &proc_macro2::TokenStream,
             delete_many_tx_bind: &proc_macro2::TokenStream,
             delete_many_tx_ok: &proc_macro2::TokenStream,
             delete_many_post_publish: &proc_macro2::TokenStream,
             delete_many_root_mark: &proc_macro2::TokenStream| {
                let before_delete_loop = before_delete_loop(delete_many_root_mark);
                quote! {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    use ::autumn_web::reexports::diesel_async::AsyncConnection;
                    use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                    use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

                    if ids.is_empty() {
                        return Ok(());
                    }

                    #tenant_id_setup
                    let mut conn = self.__autumn_acquire_conn().await?;
                    let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());

                    #delete_many_tx_bind ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let mut current_rows = Vec::new();
                            for chunk in ids.chunks(1000) {
                                let load_query = #table_ident::table.filter(#table_ident::id.eq_any(chunk))
                                    .order(#table_ident::id.asc());
                                let chunk_rows = #load_expr
                                    .map_err(::autumn_web::AutumnError::from)?;
                                current_rows.extend(chunk_rows);
                            }

                            // #1740 + #2427: the bulk order matches `delete_by_id`.
                            //
                            // 1. Probe every `restrict` in the tree. A 409 here
                            //    fires no hook.
                            // 2. Fire each root's `before_delete`. A veto here
                            //    fires no child hook.
                            // 3. Cascade the mutating dependents, then delete the
                            //    roots.
                            //
                            // A batch root that is also another root's descendant
                            // is marked in `__autumn_deleted` after its hook runs.
                            // The cascade then skips that hook and its commit-hook
                            // enqueue, so both fire exactly once.
                            #delete_many_probe

                            #before_delete_loop

                            #delete_many_mutating

                            #delete_execution

                            #delete_many_tx_ok
                        }
                        .scope_boxed()
                    })
                    .await?;

                    ::core::mem::drop(conn);
                    #kick_dispatcher
                    #delete_many_post_publish

                    Ok(())
                }
            };
        // #2427: in the cascade forms, the root hook loop runs before the cascade.
        // Mark each root it hooks, under a key the leaf executor reads, so a root
        // that is also another root's descendant is not hooked a second time.
        // The mark's table name differs from the plain one, so the root dedup
        // check (`__autumn_deleted.contains((table, id))`) is unaffected. The
        // plain (no-cascade) form has no such set, so its token is empty.
        let delete_many_cascade_root_mark = quote! {
            __autumn_deleted.insert((::core::concat!(#table_name, "#hooked"), record.id));
        };
        // Codex P1: with no repository-attribute `dependent(...)`, dispatch the
        // bulk cascade at run time via the model's `Model::dependents()` — empty
        // (blanket) for a model with no dependents, so the byte-identical plain
        // path runs and the tx still returns `()`; non-empty for a model-declared
        // `#[has_many(dependent = ...)]`, so the runtime cascade runs. A
        // repository-attribute `dependent(...)` keeps its authoritative
        // compile-time cascade (precedence, mirroring `delete_by_id`).
        if config.dependents.is_empty() {
            let __plain = build_delete_many_body(
                &quote! {},
                &quote! {},
                &quote! {},
                &quote! { Ok(()) },
                &quote! {},
                &quote! {},
            );
            let __runtime = build_delete_many_body(
                delete_many_runtime_probe,
                delete_many_runtime_mutating,
                delete_many_cascade_tx_bind,
                delete_many_cascade_tx_ok,
                delete_many_cascade_post_publish,
                &delete_many_cascade_root_mark,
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
                delete_many_compiletime_probe,
                delete_many_compiletime_mutating,
                delete_many_cascade_tx_bind,
                delete_many_cascade_tx_ok,
                delete_many_cascade_post_publish,
                &delete_many_cascade_root_mark,
            )
        }
    };

    let upsert_many_body = quote! {
        unreachable!("upsert_many is not available when hooks are configured")
    };

    Ok(HookedMutateMany {
        update_many_body,
        delete_many_body,
        upsert_many_body,
    })
}
