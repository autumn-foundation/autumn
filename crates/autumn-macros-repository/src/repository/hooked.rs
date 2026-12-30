//! Hooked CRUD bodies: save, update and delete with lifecycle hooks.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

use super::config::RepoConfig;
use super::crud::{CrudBodies, CrudBodiesInputs};
use super::history::vh_insert_ts;
use super::hooked_bulk::{
    HookedInsertMany, HookedInsertManyInputs, HookedMutateMany, HookedMutateManyInputs,
    emit_hooked_insert_many, emit_hooked_mutate_many,
};
use super::naming::{generate_topic_format, generate_topic_ref, to_snake_case};

pub(super) struct HookedSave {
    pub(super) save_body: TokenStream,
}

/// What [`emit_hooked_save`] needs beyond [`RepoConfig`].
pub(super) struct HookedSaveInputs<'a> {
    /// Counter-cache token: `serialize`.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache token: `after insert`.
    pub(super) cc_after_insert: &'a TokenStream,
}

/// The single-row save body of [`emit_crud_bodies_hooked`].
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_hooked_save(config: &RepoConfig, inputs: &HookedSaveInputs<'_>) -> HookedSave {
    let HookedSaveInputs {
        cc_serialize,
        cc_after_insert,
    } = *inputs;
    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;

    // ── save (hooked) ─────────────────────────────────
    // ── save (hooked) ─────────────────────────────────
    // Pre-compute version-history snippet for CREATE in commit_hooks paths.
    let vh_create_in_hooks = if config.versioned {
        let vh = vh_insert_ts(
            table_name,
            "insert",
            true,
            &quote! { record },
            None,
            &quote! { conn },
            model_name,
            config.ledgered,
        );
        quote! { #vh }
    } else {
        quote! {}
    };

    let save_body = if config.tenant_scoped {
        if commit_hooks_enabled {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

                let tenant_id = if self.across_tenants {
                    ::autumn_web::__private::current_tenant_string()
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                Self::__autumn_register_repository_commit_hooks();
                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record) = ::autumn_web::__private::scoped_transaction::<(#model_name, MutationContext, ::std::string::String, ::std::string::String, ::autumn_web::reexports::serde_json::Value), ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let mut input = new.clone();
                            let mut ctx = MutationContext::new(MutationOp::Create);
                            let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                                ::core::option::Option::None;
                            if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                                ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                                __autumn_commit_hook_discriminator =
                                    ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                            }

                            // before_create can validate/reject/rewrite
                            self.hooks.before_create(&mut ctx, &mut input).await?;

                            let record = if let ::core::option::Option::Some(ref t) = tenant_id {
                                ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                    .values(::autumn_web::tenancy::TenantInsertable::tenant_values(input.clone(), t))
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                            } else {
                                ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                    .values(input)
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                            }
                            .map_err(::autumn_web::AutumnError::from)?;

                            #vh_create_in_hooks

                            let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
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

                            #cc_after_insert
                            Ok((record, ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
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

                Ok(record)
            }
        } else {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

                let tenant_id = if self.across_tenants {
                    ::autumn_web::__private::current_tenant_string()
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };
                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx) = ::autumn_web::__private::scoped_transaction::<(#model_name, MutationContext), ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let mut input = new.clone();
                            let mut ctx = MutationContext::new(MutationOp::Create);

                            self.hooks.before_create(&mut ctx, &mut input).await?;

                            let record = if let ::core::option::Option::Some(ref t) = tenant_id {
                                ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                    .values(::autumn_web::tenancy::TenantInsertable::tenant_values(input.clone(), t))
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                            } else {
                                ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                    .values(input)
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                            }
                            .map_err(::autumn_web::AutumnError::from)?;

                            #vh_create_in_hooks

                            #cc_after_insert
                            Ok((record, ctx))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
                self.hooks.after_create(&mut ctx, &record).await?;

                Ok(record)
            }
        }
    } else {
        if commit_hooks_enabled {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

                Self::__autumn_register_repository_commit_hooks();
                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record) = ::autumn_web::__private::scoped_transaction::<(#model_name, MutationContext, ::std::string::String, ::std::string::String, ::autumn_web::reexports::serde_json::Value), ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let mut input = new.clone();
                            let mut ctx = MutationContext::new(MutationOp::Create);
                            let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                                ::core::option::Option::None;
                            if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                                ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                                __autumn_commit_hook_discriminator =
                                    ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                            }

                            // before_create can validate/reject/rewrite
                            self.hooks.before_create(&mut ctx, &mut input).await?;

                            let record = ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(input)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                                .map_err(::autumn_web::AutumnError::from)?;

                            #vh_create_in_hooks

                            let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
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

                            #cc_after_insert
                            Ok((record, ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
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

                Ok(record)
            }
        } else if config.versioned {
            let vh_insert = vh_insert_ts(
                table_name,
                "insert",
                true,
                &quote! { record },
                None,
                &quote! { conn },
                model_name,
                config.ledgered,
            );
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx) = ::autumn_web::__private::scoped_transaction::<(#model_name, MutationContext), ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let mut input = new.clone();
                            let mut ctx = MutationContext::new(MutationOp::Create);

                            self.hooks.before_create(&mut ctx, &mut input).await?;

                            let record = ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(input)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                                .map_err(::autumn_web::AutumnError::from)?;

                            #vh_insert

                            #cc_after_insert
                            Ok((record, ctx))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
                self.hooks.after_create(&mut ctx, &record).await?;

                Ok(record)
            }
        } else {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx) = ::autumn_web::__private::scoped_transaction::<(#model_name, MutationContext), ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let mut input = new.clone();
                            let mut ctx = MutationContext::new(MutationOp::Create);

                            self.hooks.before_create(&mut ctx, &mut input).await?;

                            let record = ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                                .values(input)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                                .map_err(::autumn_web::AutumnError::from)?;

                            #cc_after_insert
                            Ok((record, ctx))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
                self.hooks.after_create(&mut ctx, &record).await?;

                Ok(record)
            }
        }
    };

    HookedSave { save_body }
}

pub(super) struct HookedUpdate {
    pub(super) update_body: TokenStream,
}

/// What [`emit_hooked_update`] needs beyond [`RepoConfig`].
pub(super) struct HookedUpdateInputs<'a> {
    /// Binds the commit-hook context the update path enqueues under.
    pub(super) enqueue_context_setup: &'a TokenStream,
    /// Names that bound context at the enqueue call.
    pub(super) enqueue_context_ref: &'a TokenStream,
    /// Binds the commit-hook context the update path finalizes under.
    pub(super) finalize_context_setup: &'a TokenStream,
    /// Names that bound context at the finalize call.
    pub(super) finalize_context_ref: &'a TokenStream,
    /// Counter-cache token: `capture`.
    pub(super) cc_capture: &'a TokenStream,
    /// Counter-cache token: `after update`.
    pub(super) cc_after_update: &'a TokenStream,
}

/// The single-row update body of [`emit_crud_bodies_hooked`].
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_hooked_update(
    config: &RepoConfig,
    inputs: &HookedUpdateInputs<'_>,
) -> HookedUpdate {
    let HookedUpdateInputs {
        enqueue_context_setup,
        enqueue_context_ref,
        finalize_context_setup,
        finalize_context_ref,
        cc_capture,
        cc_after_update,
    } = *inputs;
    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;

    // ── update (hooked) ───────────────────────────────
    let draft_ext_trait = format_ident!("{}DraftExt", model_name);
    // Pre-compute version-history snippet for UPDATE in commit_hooks paths.
    let vh_update_in_hooks = if config.versioned {
        let vh = vh_insert_ts(
            table_name,
            "update",
            true,
            &quote! { record },
            Some(&quote! { __vh_before }),
            &quote! { conn },
            model_name,
            config.ledgered,
        );
        quote! { #vh }
    } else {
        quote! {}
    };

    let update_body = if config.tenant_scoped {
        if commit_hooks_enabled {
            quote! {
                // One of the five update bodies this function emits. Each one locks the row
                // with `maybe_for_update!` in both arms before `before_update` reads it, so a
                // concurrent update is not overwritten by a stale read. The test
                // `every_update_copy_locks_the_row_it_reads` fails when one does not.
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks, UpdateDraft};
                use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};

                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };

                Self::__autumn_register_repository_commit_hooks();
                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record, __autumn_previous_topic, __autumn_previous_id) = ::autumn_web::__private::scoped_immediate_transaction::<(#model_name, MutationContext, ::std::string::String, ::std::string::String, ::autumn_web::reexports::serde_json::Value, ::core::option::Option<::std::string::String>, ::core::option::Option<::std::string::String>), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                        async move {
                            let mut ctx = MutationContext::new(MutationOp::Update);
                            #cc_capture
                            let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                                ::core::option::Option::None;
                            if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                                ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                                __autumn_commit_hook_discriminator =
                                    ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                            }
                            let (record, __vh_before): (#model_name, ::core::option::Option<#model_name>) = if let ::core::option::Option::Some(expected_version) =
                                changes.__autumn_lock_version_expected()
                            {
                                let load_query = #table_ident::table.find(id);
                                let current = if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).first::<#model_name>(conn).await
                                } else {
                                    ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                                }
                                .optional()
                                .map_err(::autumn_web::AutumnError::from)?
                                .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                    format!("{} with id {} not found", stringify!(#model_name), id)
                                ))?;

                                if let ::core::option::Option::Some(actual_version) =
                                    current.__autumn_lock_version_actual()
                                {
                                    if actual_version != expected_version {
                                        return Err(::autumn_web::AutumnError::conflict(
                                            ::autumn_web::RepositoryError::Conflict {
                                                id,
                                                expected_version,
                                                actual_version: ::core::option::Option::Some(actual_version),
                                            },
                                        ));
                                    }
                                }

                                let __vh_before_inner = current.clone();
                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    draft.after.tenant_id = ::core::convert::From::from(t.as_str());
                                }
                                self.hooks.before_update(&mut ctx, &mut draft).await?;
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    draft.after.tenant_id = ::core::convert::From::from(t.as_str());
                                }

                                let proposed = draft.into_after();
                                let update_target = #table_ident::table.find(id);
                                let updated = if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::reexports::diesel::update(update_target.filter(#table_ident::tenant_id.eq(t)))
                                        .set(proposed.clone())
                                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                        .await
                                } else {
                                    ::autumn_web::reexports::diesel::update(update_target)
                                        .set(proposed.clone())
                                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                        .await
                                }
                                .map_err(::autumn_web::AutumnError::from)?;
                                (updated, ::core::option::Option::Some(__vh_before_inner))
                            } else {
                                let load_query = #table_ident::table.find(id);
                                let current = if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).first::<#model_name>(conn).await
                                } else {
                                    ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                                }
                                .optional()
                                .map_err(::autumn_web::AutumnError::from)?
                                .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                    format!("{} with id {} not found", stringify!(#model_name), id)
                                ))?;

                                let __vh_before_inner = current.clone();
                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    draft.after.tenant_id = ::core::convert::From::from(t.as_str());
                                }
                                self.hooks.before_update(&mut ctx, &mut draft).await?;
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    draft.after.tenant_id = ::core::convert::From::from(t.as_str());
                                }

                                let proposed = draft.into_after();
                                let update_target = #table_ident::table.find(id);
                                let updated = if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::reexports::diesel::update(update_target.filter(#table_ident::tenant_id.eq(t)))
                                        .set(proposed.clone())
                                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                        .await
                                } else {
                                    ::autumn_web::reexports::diesel::update(update_target)
                                        .set(proposed.clone())
                                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                        .await
                                }
                                .map_err(::autumn_web::AutumnError::from)?;
                                (updated, ::core::option::Option::Some(__vh_before_inner))
                            };

                            if let ::core::option::Option::Some(ref __vh_before) = __vh_before {
                                #vh_update_in_hooks
                            }

                            #enqueue_context_setup
                            let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                            let (__autumn_commit_hook_id, __autumn_commit_hook_owner) = ::autumn_web::__private::enqueue_repository_commit_hook_pending_on_conn(
                                conn,
                                Self::__autumn_repository_commit_hook_key(),
                                "update",
                                ctx.idempotency_key.as_deref(),
                                __autumn_commit_hook_discriminator.as_deref(),
                                #enqueue_context_ref,
                                &__autumn_commit_hook_record,
                            )
                            .await?;

                            #cc_after_update
                            Ok((record, ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record, __autumn_previous_topic, __autumn_previous_id))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
                let __autumn_pending_heartbeat =
                    ::autumn_web::__private::start_repository_commit_hook_pending_finalizer_heartbeat(
                        self.pool.clone(),
                        __autumn_commit_hook_id.clone(),
                        __autumn_commit_hook_owner.clone(),
                    );
                let __autumn_after_update = ::autumn_web::__private::catch_repository_after_hook_unwind(
                    self.hooks.after_update(&mut ctx, &record)
                )
                .await;
                match __autumn_after_update {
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
                            "after_update panicked",
                        )
                        .await;
                        __autumn_pending_heartbeat.cancel();
                        if self.idempotency.is_some() {
                            return ::core::result::Result::Err(
                                ::autumn_web::idempotency::__cache_committed_error_response(
                                    ::autumn_web::AutumnError::internal_server_error_msg("after_update panicked")
                                )
                            );
                        }
                        ::std::panic::resume_unwind(__autumn_panic);
                    }
                }
                #finalize_context_setup
                let __autumn_finalize_result = ::autumn_web::__private::finalize_repository_commit_hook_after_hook(
                    &self.pool,
                    &__autumn_commit_hook_id,
                    &__autumn_commit_hook_owner,
                    #finalize_context_ref,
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
                            "failed to finalize repository update commit hook after mutation commit; failing request closed"
                        );
                        return ::core::result::Result::Err(
                            ::autumn_web::idempotency::__cache_committed_error_response(__autumn_error)
                        );
                    }
                }

                Ok(record)
            }
        } else {
            quote! {
                // One of the five update bodies this function emits. Each one locks the row
                // with `maybe_for_update!` in both arms before `before_update` reads it, so a
                // concurrent update is not overwritten by a stale read. The test
                // `every_update_copy_locks_the_row_it_reads` fails when one does not.
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks, UpdateDraft};
                use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};

                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::__private::current_tenant_string()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                    ::core::option::Option::Some(t)
                };

                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx) = ::autumn_web::__private::scoped_immediate_transaction::<(#model_name, MutationContext), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                        async move {
                            let mut ctx = MutationContext::new(MutationOp::Update);
                            #cc_capture
                            let (record, __vh_before): (#model_name, ::core::option::Option<#model_name>) = if let ::core::option::Option::Some(expected_version) =
                                changes.__autumn_lock_version_expected()
                            {
                                let load_query = #table_ident::table.find(id);
                                let current = if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).first::<#model_name>(conn).await
                                } else {
                                    ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                                }
                                .optional()
                                .map_err(::autumn_web::AutumnError::from)?
                                .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                    format!("{} with id {} not found", stringify!(#model_name), id)
                                ))?;

                                if let ::core::option::Option::Some(actual_version) =
                                    current.__autumn_lock_version_actual()
                                {
                                    if actual_version != expected_version {
                                        return Err(::autumn_web::AutumnError::conflict(
                                            ::autumn_web::RepositoryError::Conflict {
                                                id,
                                                expected_version,
                                                actual_version: ::core::option::Option::Some(actual_version),
                                            },
                                        ));
                                    }
                                }

                                let __vh_before_inner = current.clone();
                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    draft.after.tenant_id = ::core::convert::From::from(t.as_str());
                                }
                                self.hooks.before_update(&mut ctx, &mut draft).await?;
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    draft.after.tenant_id = ::core::convert::From::from(t.as_str());
                                }

                                let proposed = draft.into_after();
                                let update_target = #table_ident::table.find(id);
                                let updated = if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::reexports::diesel::update(update_target.filter(#table_ident::tenant_id.eq(t)))
                                        .set(proposed.clone())
                                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                        .await
                                } else {
                                    ::autumn_web::reexports::diesel::update(update_target)
                                        .set(proposed.clone())
                                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                        .await
                                }
                                .map_err(::autumn_web::AutumnError::from)?;
                                (updated, ::core::option::Option::Some(__vh_before_inner))
                            } else {
                                let load_query = #table_ident::table.find(id);
                                let current = if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).first::<#model_name>(conn).await
                                } else {
                                    ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                                }
                                .optional()
                                .map_err(::autumn_web::AutumnError::from)?
                                .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                    format!("{} with id {} not found", stringify!(#model_name), id)
                                ))?;

                                let __vh_before_inner = current.clone();
                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    draft.after.tenant_id = ::core::convert::From::from(t.as_str());
                                }
                                self.hooks.before_update(&mut ctx, &mut draft).await?;
                                if let ::core::option::Option::Some(ref t) = tenant_id {
                                    draft.after.tenant_id = ::core::convert::From::from(t.as_str());
                                }

                                let proposed = draft.into_after();
                                let update_target = #table_ident::table.find(id);
                                let updated = if let ::core::option::Option::Some(ref t) = tenant_id {
                                    ::autumn_web::reexports::diesel::update(update_target.filter(#table_ident::tenant_id.eq(t)))
                                        .set(proposed.clone())
                                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                        .await
                                } else {
                                    ::autumn_web::reexports::diesel::update(update_target)
                                        .set(proposed.clone())
                                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                        .await
                                }
                                .map_err(::autumn_web::AutumnError::from)?;
                                (updated, ::core::option::Option::Some(__vh_before_inner))
                            };

                            if let ::core::option::Option::Some(ref __vh_before) = __vh_before {
                                #vh_update_in_hooks
                            }

                            #cc_after_update
                            Ok((record, ctx))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
                self.hooks.after_update(&mut ctx, &record).await?;

                Ok(record)
            }
        }
    } else {
        if commit_hooks_enabled {
            quote! {
                // One of the five update bodies this function emits. Each one locks the row
                // with `maybe_for_update!` in both arms before `before_update` reads it, so a
                // concurrent update is not overwritten by a stale read. The test
                // `every_update_copy_locks_the_row_it_reads` fails when one does not.
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks, UpdateDraft};
                use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};

                Self::__autumn_register_repository_commit_hooks();
                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record, __autumn_previous_topic, __autumn_previous_id) = ::autumn_web::__private::scoped_immediate_transaction::<(#model_name, MutationContext, ::std::string::String, ::std::string::String, ::autumn_web::reexports::serde_json::Value, ::core::option::Option<::std::string::String>, ::core::option::Option<::std::string::String>), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                        async move {
                            let mut ctx = MutationContext::new(MutationOp::Update);
                            #cc_capture
                            let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                                ::core::option::Option::None;
                            if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                                ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                                __autumn_commit_hook_discriminator =
                                    ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                            }
                            let (record, __vh_before): (#model_name, ::core::option::Option<#model_name>) = if let ::core::option::Option::Some(expected_version) =
                                changes.__autumn_lock_version_expected()
                            {
                                // SELECT FOR UPDATE grabs an exclusive row lock so
                                // no concurrent writer can commit between our
                                // version check and the UPDATE below.
                                let current = ::autumn_web::maybe_for_update!(#table_ident::table
                                    .find(id).select(#model_name::as_select()))

                                    .first::<#model_name>(conn)
                                    .await
                                    .optional()
                                    .map_err(::autumn_web::AutumnError::from)?
                                    .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                        format!("{} with id {} not found", stringify!(#model_name), id)
                                    ))?;

                                if let ::core::option::Option::Some(actual_version) =
                                    current.__autumn_lock_version_actual()
                                {
                                    if actual_version != expected_version {
                                        return Err(::autumn_web::AutumnError::conflict(
                                            ::autumn_web::RepositoryError::Conflict {
                                                id,
                                                expected_version,
                                                actual_version: ::core::option::Option::Some(actual_version),
                                            },
                                        ));
                                    }
                                }

                                let __vh_before_inner = current.clone();
                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                self.hooks.before_update(&mut ctx, &mut draft).await?;

                                let proposed = draft.into_after();
                                let updated = ::autumn_web::reexports::diesel::update(#table_ident::table.find(id))
                                    .set(proposed.clone())
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;
                                (updated, ::core::option::Option::Some(__vh_before_inner))
                            } else {
                                // Load current record
                                let current = ::autumn_web::maybe_for_update!(#table_ident::table
                                    .find(id).select(#model_name::as_select()))

                                    .first::<#model_name>(conn)
                                    .await
                                    .optional()
                                    .map_err(::autumn_web::AutumnError::from)?
                                    .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                        format!("{} with id {} not found", stringify!(#model_name), id)
                                    ))?;

                                let __vh_before_inner = current.clone();
                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                self.hooks.before_update(&mut ctx, &mut draft).await?;

                                let proposed = draft.into_after();
                                let updated = ::autumn_web::reexports::diesel::update(#table_ident::table.find(id))
                                    .set(proposed.clone())
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;
                                (updated, ::core::option::Option::Some(__vh_before_inner))
                            };

                            if let ::core::option::Option::Some(ref __vh_before) = __vh_before {
                                #vh_update_in_hooks
                            }

                            #enqueue_context_setup
                            let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                            let (__autumn_commit_hook_id, __autumn_commit_hook_owner) = ::autumn_web::__private::enqueue_repository_commit_hook_pending_on_conn(
                                conn,
                                Self::__autumn_repository_commit_hook_key(),
                                "update",
                                ctx.idempotency_key.as_deref(),
                                __autumn_commit_hook_discriminator.as_deref(),
                                #enqueue_context_ref,
                                &__autumn_commit_hook_record,
                            )
                            .await?;

                            #cc_after_update
                            Ok((record, ctx, __autumn_commit_hook_id, __autumn_commit_hook_owner, __autumn_commit_hook_record, __autumn_previous_topic, __autumn_previous_id))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
                let __autumn_pending_heartbeat =
                    ::autumn_web::__private::start_repository_commit_hook_pending_finalizer_heartbeat(
                        self.pool.clone(),
                        __autumn_commit_hook_id.clone(),
                        __autumn_commit_hook_owner.clone(),
                    );
                let __autumn_after_update = ::autumn_web::__private::catch_repository_after_hook_unwind(
                    self.hooks.after_update(&mut ctx, &record)
                )
                .await;
                match __autumn_after_update {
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
                            "after_update panicked",
                        )
                        .await;
                        __autumn_pending_heartbeat.cancel();
                        if self.idempotency.is_some() {
                            return ::core::result::Result::Err(
                                ::autumn_web::idempotency::__cache_committed_error_response(
                                    ::autumn_web::AutumnError::internal_server_error_msg("after_update panicked")
                                )
                            );
                        }
                        ::std::panic::resume_unwind(__autumn_panic);
                    }
                }
                #finalize_context_setup
                let __autumn_finalize_result = ::autumn_web::__private::finalize_repository_commit_hook_after_hook(
                    &self.pool,
                    &__autumn_commit_hook_id,
                    &__autumn_commit_hook_owner,
                    #finalize_context_ref,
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
                            "failed to finalize repository update commit hook after mutation commit; failing request closed"
                        );
                        return ::core::result::Result::Err(
                            ::autumn_web::idempotency::__cache_committed_error_response(__autumn_error)
                        );
                    }
                }

                Ok(record)
            }
        } else if config.versioned {
            let vh_insert = vh_insert_ts(
                table_name,
                "update",
                true,
                &quote! { record },
                Some(&quote! { __vh_before }),
                &quote! { conn },
                model_name,
                config.ledgered,
            );
            quote! {
                // One of the five update bodies this function emits. Each one locks the row
                // with `maybe_for_update!` in both arms before `before_update` reads it, so a
                // concurrent update is not overwritten by a stale read. The test
                // `every_update_copy_locks_the_row_it_reads` fails when one does not.
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks, UpdateDraft};
                use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};

                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx) = ::autumn_web::__private::scoped_immediate_transaction::<(#model_name, MutationContext), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                        async move {
                            let mut ctx = MutationContext::new(MutationOp::Update);
                            #cc_capture
                            let (record, __vh_before): (#model_name, #model_name) = if let ::core::option::Option::Some(expected_version) =
                                changes.__autumn_lock_version_expected()
                            {
                                let current = ::autumn_web::maybe_for_update!(#table_ident::table
                                    .find(id).select(#model_name::as_select()))

                                    .first::<#model_name>(conn)
                                    .await
                                    .optional()
                                    .map_err(::autumn_web::AutumnError::from)?
                                    .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                        format!("{} with id {} not found", stringify!(#model_name), id)
                                    ))?;

                                if let ::core::option::Option::Some(actual_version) =
                                    current.__autumn_lock_version_actual()
                                {
                                    if actual_version != expected_version {
                                        return Err(::autumn_web::AutumnError::conflict(
                                            ::autumn_web::RepositoryError::Conflict {
                                                id,
                                                expected_version,
                                                actual_version: ::core::option::Option::Some(actual_version),
                                            },
                                        ));
                                    }
                                }

                                let __vh_before = current.clone();
                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                self.hooks.before_update(&mut ctx, &mut draft).await?;

                                let proposed = draft.into_after();
                                let updated = ::autumn_web::reexports::diesel::update(#table_ident::table.find(id))
                                    .set(proposed.clone())
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;
                                (updated, __vh_before)
                            } else {
                                let current = ::autumn_web::maybe_for_update!(#table_ident::table
                                    .find(id).select(#model_name::as_select()))
                                    .first::<#model_name>(conn)
                                    .await
                                    .optional()
                                    .map_err(::autumn_web::AutumnError::from)?
                                    .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                        format!("{} with id {} not found", stringify!(#model_name), id)
                                    ))?;

                                let __vh_before = current.clone();
                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                self.hooks.before_update(&mut ctx, &mut draft).await?;

                                let proposed = draft.into_after();
                                let updated = ::autumn_web::reexports::diesel::update(#table_ident::table.find(id))
                                    .set(proposed.clone())
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;
                                (updated, __vh_before)
                            };

                            #vh_insert

                            #cc_after_update
                            Ok((record, ctx))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
                self.hooks.after_update(&mut ctx, &record).await?;

                Ok(record)
            }
        } else {
            quote! {
                // One of the five update bodies this function emits. Each one locks the row
                // with `maybe_for_update!` in both arms before `before_update` reads it, so a
                // concurrent update is not overwritten by a stale read. The test
                // `every_update_copy_locks_the_row_it_reads` fails when one does not.
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks, UpdateDraft};
                use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};

                let mut conn = self.__autumn_acquire_conn().await?;
                let (record, mut ctx) = ::autumn_web::__private::scoped_immediate_transaction::<(#model_name, MutationContext), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                        async move {
                            let mut ctx = MutationContext::new(MutationOp::Update);
                            #cc_capture
                            let record: #model_name = if let ::core::option::Option::Some(expected_version) =
                                changes.__autumn_lock_version_expected()
                            {
                                let current = ::autumn_web::maybe_for_update!(#table_ident::table
                                    .find(id).select(#model_name::as_select()))

                                    .first::<#model_name>(conn)
                                    .await
                                    .optional()
                                    .map_err(::autumn_web::AutumnError::from)?
                                    .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                        format!("{} with id {} not found", stringify!(#model_name), id)
                                    ))?;

                                if let ::core::option::Option::Some(actual_version) =
                                    current.__autumn_lock_version_actual()
                                {
                                    if actual_version != expected_version {
                                        return Err(::autumn_web::AutumnError::conflict(
                                            ::autumn_web::RepositoryError::Conflict {
                                                id,
                                                expected_version,
                                                actual_version: ::core::option::Option::Some(actual_version),
                                            },
                                        ));
                                    }
                                }

                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                self.hooks.before_update(&mut ctx, &mut draft).await?;

                                let proposed = draft.into_after();
                                ::autumn_web::reexports::diesel::update(#table_ident::table.find(id))
                                    .set(proposed.clone())
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?
                            } else {
                                let current = ::autumn_web::maybe_for_update!(#table_ident::table
                                    .find(id).select(#model_name::as_select()))
                                    .first::<#model_name>(conn)
                                    .await
                                    .optional()
                                    .map_err(::autumn_web::AutumnError::from)?
                                    .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                        format!("{} with id {} not found", stringify!(#model_name), id)
                                    ))?;

                                let mut draft = <UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?;
                                self.hooks.before_update(&mut ctx, &mut draft).await?;

                                let proposed = draft.into_after();
                                ::autumn_web::reexports::diesel::update(#table_ident::table.find(id))
                                    .set(proposed.clone())
                                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?
                            };

                            #cc_after_update
                            Ok((record, ctx))
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
                self.hooks.after_update(&mut ctx, &record).await?;

                Ok(record)
            }
        }
    };

    HookedUpdate { update_body }
}

pub(super) struct HookedDelete {
    pub(super) delete_body: TokenStream,
}

/// What [`emit_hooked_delete`] needs beyond [`RepoConfig`].
pub(super) struct HookedDeleteInputs<'a> {
    /// The soft-delete `WHERE deleted_at IS NULL` fragment, or nothing.
    pub(super) sd_filter: &'a TokenStream,
    /// Counter-cache token: `serialize`.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache token: `before delete`.
    pub(super) cc_before_delete: &'a TokenStream,
}

/// The single-row delete body of [`emit_crud_bodies_hooked`].
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_hooked_delete(
    config: &RepoConfig,
    inputs: &HookedDeleteInputs<'_>,
) -> HookedDelete {
    let HookedDeleteInputs {
        sd_filter,
        cc_serialize,
        cc_before_delete,
    } = *inputs;
    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;

    // ── delete (hooked) ───────────────────────────────
    //
    // The core mutation differs for soft-delete repositories:
    // - hard delete: `DELETE FROM table WHERE id = $1`
    // - soft delete: `UPDATE table SET deleted_at = now() WHERE id = $1`
    // Both paths still fire before_delete / after_delete_commit hooks.
    let hooked_delete_mutation_stmt = if config.soft_delete {
        quote! {
            let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
            let __autumn_deleted = ::autumn_web::reexports::diesel::update(
                #table_ident::table.find(id).filter(#table_ident::deleted_at.is_null())
            )
                .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                .execute(conn)
                .await
                .map_err(::autumn_web::AutumnError::from)?;
            if __autumn_deleted == 0 {
                return Err(::autumn_web::AutumnError::not_found_msg(
                    format!("{} with id {} not found", stringify!(#model_name), id)
                ));
            }
        }
    } else {
        quote! {
            let __autumn_deleted = ::autumn_web::reexports::diesel::delete(#table_ident::table.find(id))
                .execute(conn)
                .await
                .map_err(::autumn_web::AutumnError::from)?;
            if __autumn_deleted == 0 {
                return Err(::autumn_web::AutumnError::not_found_msg(
                    format!("{} with id {} not found", stringify!(#model_name), id)
                ));
            }
        }
    };

    // Pre-compute version-history snippets for DELETE in commit_hooks and no-hooks paths.
    let vh_delete_in_hooks = if config.versioned {
        let vh = vh_insert_ts(
            table_name,
            "delete",
            true,
            &quote! { record },
            None,
            &quote! { conn },
            model_name,
            config.ledgered,
        );
        quote! { #vh }
    } else {
        quote! {}
    };

    let delete_body = if config.tenant_scoped {
        let tenant_id_setup = quote! {
            let tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
        };
        if commit_hooks_enabled {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

                #tenant_id_setup
                Self::__autumn_register_repository_commit_hooks();
                let mut conn = self.__autumn_acquire_conn().await?;
                ::autumn_web::__private::scoped_immediate_transaction::<(), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let mut ctx = MutationContext::new(MutationOp::Delete);
                            let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                                ::core::option::Option::None;
                            if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                                ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                                __autumn_commit_hook_discriminator =
                                    ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                            }

                            // Load current record for before_delete context.
                            // Apply the same soft-delete predicate as the mutation so
                            // hooks only run when the row is actually deletable.
                            let load_query = #table_ident::table.find(id) #sd_filter;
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

                            self.hooks.before_delete(&mut ctx, &record).await?;

                            #cc_before_delete
                            #hooked_delete_mutation_stmt

                            #vh_delete_in_hooks

                            let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                            ::autumn_web::__private::enqueue_repository_commit_hook_on_conn(
                                conn,
                                Self::__autumn_repository_commit_hook_key(),
                                "delete",
                                ctx.idempotency_key.as_deref(),
                                __autumn_commit_hook_discriminator.as_deref(),
                                &ctx,
                                &__autumn_commit_hook_record,
                            )
                            .await?;

                            Ok(())
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);
                ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool);

                Ok(())
            }
        } else {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

                #tenant_id_setup
                let mut conn = self.__autumn_acquire_conn().await?;
                ::autumn_web::__private::scoped_immediate_transaction::<(), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                        async move {
                            #cc_serialize
                            let mut ctx = MutationContext::new(MutationOp::Delete);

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

                            self.hooks.before_delete(&mut ctx, &record).await?;

                            #cc_before_delete
                            #hooked_delete_mutation_stmt

                            #vh_delete_in_hooks

                            Ok(())
                        }
                        .scope_boxed()
                    })
                    .await?;
                ::core::mem::drop(conn);

                Ok(())
            }
        }
    } else if commit_hooks_enabled {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

            Self::__autumn_register_repository_commit_hooks();
            let mut conn = self.__autumn_acquire_conn().await?;
            ::autumn_web::__private::scoped_immediate_transaction::<(), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                    async move {
                        #cc_serialize
                        let mut ctx = MutationContext::new(MutationOp::Delete);
                        let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                            ::core::option::Option::None;
                        if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                            ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                            __autumn_commit_hook_discriminator =
                                ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                        }

                        // Load current record for before_delete context.
                        let load_query = #table_ident::table.find(id) #sd_filter;
                        let record = ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                        .optional()
                        .map_err(::autumn_web::AutumnError::from)?
                        .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {} not found", stringify!(#model_name), id)
                        ))?;

                        self.hooks.before_delete(&mut ctx, &record).await?;

                        #cc_before_delete
                        #hooked_delete_mutation_stmt

                        #vh_delete_in_hooks

                        let __autumn_commit_hook_record = record.__autumn_commit_hook_to_value()?;
                        ::autumn_web::__private::enqueue_repository_commit_hook_on_conn(
                            conn,
                            Self::__autumn_repository_commit_hook_key(),
                            "delete",
                            ctx.idempotency_key.as_deref(),
                            __autumn_commit_hook_discriminator.as_deref(),
                            &ctx,
                            &__autumn_commit_hook_record,
                        )
                        .await?;

                        Ok(())
                    }
                    .scope_boxed()
                })
                .await?;
            ::core::mem::drop(conn);
            ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool);

            Ok(())
        }
    } else if config.versioned {
        let vh_insert = vh_insert_ts(
            table_name,
            "delete",
            true,
            &quote! { record },
            None,
            &quote! { conn },
            model_name,
            config.ledgered,
        );
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

            let mut conn = self.__autumn_acquire_conn().await?;
            ::autumn_web::__private::scoped_immediate_transaction::<(), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                    async move {
                        #cc_serialize
                        let mut ctx = MutationContext::new(MutationOp::Delete);

                        let load_query = #table_ident::table.find(id);
                        let record = ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                        .optional()
                        .map_err(::autumn_web::AutumnError::from)?
                        .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {} not found", stringify!(#model_name), id)
                        ))?;

                        self.hooks.before_delete(&mut ctx, &record).await?;

                        #cc_before_delete
                        #hooked_delete_mutation_stmt

                        #vh_insert

                        Ok(())
                    }
                    .scope_boxed()
                })
                .await?;
            ::core::mem::drop(conn);

            Ok(())
        }
    } else {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks};

            let mut conn = self.__autumn_acquire_conn().await?;
            ::autumn_web::__private::scoped_immediate_transaction::<(), ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                    async move {
                        #cc_serialize
                        let mut ctx = MutationContext::new(MutationOp::Delete);

                        let load_query = #table_ident::table.find(id);
                        let record = ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                        .optional()
                        .map_err(::autumn_web::AutumnError::from)?
                        .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {} not found", stringify!(#model_name), id)
                        ))?;

                        self.hooks.before_delete(&mut ctx, &record).await?;

                        #cc_before_delete
                        #hooked_delete_mutation_stmt

                        Ok(())
                    }
                    .scope_boxed()
                })
                .await?;
            ::core::mem::drop(conn);

            Ok(())
        }
    };

    HookedDelete { delete_body }
}

/// The `hooks = ...` arm of [`emit_crud_bodies`].
///
/// [`emit_crud_bodies`]: super::crud::emit_crud_bodies
// The same grandfathered allows `repository_macro` carries: this body was
// lifted out of it verbatim, so the lint surface moved with the code.
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_crud_bodies_hooked(
    config: &RepoConfig,
    inputs: &CrudBodiesInputs<'_>,
    hooks_ident: &Ident,
) -> Result<CrudBodies, TokenStream> {
    let CrudBodiesInputs {
        pg_name,
        sd_filter,
        read_route_init,
        validate_item_result,
        cascade,
        cc_serialize,
        cc_capture,
        cc_capture_many,
        cc_after_insert,
        cc_after_insert_chunk,
        cc_after_update,
        cc_after_update_chunk,
        cc_before_delete,
        cc_before_delete_chunk,
        tenant_struct_field,
        tenant_clone_field,
        tenant_init_field,
        shards_struct_field,
        shards_clone_field,
        shards_none_field,
        bcast_struct_field,
        bcast_clone_field,
        bcast_field_some_state,
        ..
    } = *inputs;

    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;

    // ── Struct fields with hooks ───────────────────────
    let idempotency_struct_field = if commit_hooks_enabled {
        quote! {
            idempotency: ::core::option::Option<::autumn_web::idempotency::IdempotencyContext>,
        }
    } else {
        quote! {}
    };
    let idempotency_clone_field = if commit_hooks_enabled {
        quote! {
            idempotency: self.idempotency.clone(),
        }
    } else {
        quote! {}
    };

    let struct_fields = quote! {
        pool: ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
            ::autumn_web::RuntimeConnection,
        >,
        hooks: #hooks_ident,
        #idempotency_struct_field
        #tenant_struct_field
        #shards_struct_field
        /// Read-routing snapshot for generated read-only methods (#971).
        __autumn_read_route: ::autumn_web::repository::ReadRoute,
        /// Statement timeout to apply on every connection checkout (ms).
        /// `Some(0)` = no limit, `None` = the timeout of the database role.
        __autumn_statement_timeout_ms: ::core::option::Option<u64>,
        /// Slow-query logging threshold.
        __autumn_slow_threshold: ::std::time::Duration,
        /// Route path from `MatchedPath` for metrics labels.
        __autumn_route: ::std::option::Option<::std::string::String>,
        #bcast_struct_field
    };

    let clone_impl = quote! {
        impl ::core::clone::Clone for #pg_name {
            fn clone(&self) -> Self {
                Self {
                    pool: self.pool.clone(),
                    hooks: <#hooks_ident as ::autumn_web::hooks::RepositoryHooksClone>::autumn_clone(&self.hooks),
                    #idempotency_clone_field
                    #tenant_clone_field
                    #shards_clone_field
                    __autumn_read_route: self.__autumn_read_route.clone(),
                    __autumn_statement_timeout_ms: self.__autumn_statement_timeout_ms,
                    __autumn_slow_threshold: self.__autumn_slow_threshold,
                    __autumn_route: self.__autumn_route.clone(),
                    #bcast_clone_field
                }
            }
        }
    };

    let timeout_route_init = quote! {
        use ::autumn_web::db::DbState as _;
        // A route's `StatementTimeout` also bounds this request's `SET LOCAL`
        // (#3057).
        ::autumn_web::__private::note_route_statement_timeout(&_parts);
        // Postgres statement_timeout is a signed 32-bit integer (ms).
        const __AUTUMN_PG_TIMEOUT_MAX_MS: u64 = i32::MAX as u64;
        let __autumn_timeout_ms: ::core::option::Option<u64> = _parts
            .extensions
            .get::<::autumn_web::db::StatementTimeout>()
            .map(|t| t.0)
            .or_else(|| state.statement_timeout())
            .map(|d| {
                <u64 as ::std::convert::TryFrom<u128>>::try_from(d.as_millis())
                    .unwrap_or(__AUTUMN_PG_TIMEOUT_MAX_MS)
                    .min(__AUTUMN_PG_TIMEOUT_MAX_MS)
            });
        let __autumn_slow_threshold = state.slow_query_threshold();
        let __autumn_route: ::std::option::Option<::std::string::String> = _parts
            .extensions
            .get::<::autumn_web::reexports::axum::extract::MatchedPath>()
            .map(|p| p.as_str().to_owned());
        #read_route_init
    };

    let extractor_init = if commit_hooks_enabled {
        quote! {
            #pg_name::__autumn_register_repository_commit_hooks();
            #timeout_route_init
            Ok(#pg_name {
                pool,
                hooks: <#hooks_ident as ::autumn_web::hooks::RepositoryHooksDefault>::autumn_default(),
                idempotency: _parts
                    .extensions
                    .get::<::autumn_web::idempotency::IdempotencyContext>()
                    .cloned(),
                #tenant_init_field
                #shards_none_field
                __autumn_read_route,
                __autumn_statement_timeout_ms: __autumn_timeout_ms,
                __autumn_slow_threshold,
                __autumn_route,
                #bcast_field_some_state
            })
        }
    } else {
        quote! {
            #timeout_route_init
            Ok(#pg_name {
                pool,
                hooks: <#hooks_ident as ::autumn_web::hooks::RepositoryHooksDefault>::autumn_default(),
                #tenant_init_field
                #shards_none_field
                __autumn_read_route,
                __autumn_statement_timeout_ms: __autumn_timeout_ms,
                __autumn_slow_threshold,
                __autumn_route,
                #bcast_field_some_state
            })
        }
    };

    let (broadcast_create, broadcast_update, broadcast_delete) = if config.broadcasts {
        // Every use of this topic below is a `let __topic = ...;` read only by
        // reference, so a static topic stays its `&'static str` literal.
        let base_topic_expr = match generate_topic_ref(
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

        let default_container = format!("{}-list", config.table_name);
        let container_expr = config
            .broadcast_container
            .as_deref()
            .unwrap_or(&default_container);
        let model_prefix = to_snake_case(&config.model_name.to_string());

        // `container_expr` is a macro-time string, so the create swap id is
        // spliced as its `&'static str` literal: `publish_oob` only borrows it,
        // and a `.to_string()` here was one more allocation per broadcast create.
        let (render_expr, create_swap_id, create_swap_strategy, update_id_expr, delete_id_expr) =
            if let Some(ref render_path) = config.broadcast_render {
                let extract_id = quote! {
                    ::autumn_web::htmx::extract_html_id(&{#render_path(__record_ref)}.into_string())
                        .unwrap_or_else(|| ::std::format!("{}-{}", #model_prefix, ::autumn_web::repository::ModelPrimaryKey::primary_key_value(__record_ref)))
                };
                (
                    quote! { #render_path(__record_ref) },
                    quote! { #container_expr },
                    quote! { ::autumn_web::htmx::OobSwap::BeforeEnd },
                    extract_id.clone(),
                    extract_id,
                )
            } else {
                let dom_id = quote! { <#model_name as ::autumn_web::live::LiveFragment>::dom_id(__record_ref) };
                (
                    quote! { <#model_name as ::autumn_web::live::LiveFragment>::render_fragment(__record_ref) },
                    quote! { #container_expr },
                    quote! { <#model_name as ::autumn_web::live::LiveFragment>::insert_swap() },
                    dom_id.clone(),
                    dom_id,
                )
            };

        let create = quote! {
            {
                let __record_ref = &__record;
                if let ::core::option::Option::Some(__channels) = ::autumn_web::__private::get_global_channels() {
                    let __topic = #topic_expr;
                    let __fragment = #render_expr;
                    let __create_id: &str = #create_swap_id;
                    let __create_swap = #create_swap_strategy;
                    if let ::core::result::Result::Err(__err) = __channels
                        .broadcast()
                        .publish_oob(&__topic, __create_id, &__create_swap, &__fragment)
                    {
                        ::autumn_web::reexports::tracing::warn!(error = %__err, "auto-broadcast failed");
                    }
                }
            }
        };

        let update = quote! {
            {
                let __record_ref = &__record;
                if let ::core::option::Option::Some(__channels) = ::autumn_web::__private::get_global_channels() {
                    let __topic = #topic_expr;
                    let __fragment = #render_expr;
                    let __id = #update_id_expr;

                    let __prev_id = __ctx_val
                        .get("__autumn_previous_id")
                        .and_then(|__v| __v.as_str());

                    let __topic_changed = __ctx_val
                        .get("__autumn_previous_topic")
                        .and_then(|__v| __v.as_str())
                        .map_or(false, |__prev_topic| __prev_topic != __topic);

                    if __topic_changed {
                        if let ::core::option::Option::Some(__prev_topic) = __ctx_val
                            .get("__autumn_previous_topic")
                            .and_then(|__v| __v.as_str())
                        {
                            let __delete_id = __prev_id.unwrap_or(&__id);
                            let __delete_fragment = ::autumn_web::html! {};
                            if let ::core::result::Result::Err(__err) = __channels
                                .broadcast()
                                .publish_oob(__prev_topic, __delete_id, &::autumn_web::htmx::OobSwap::Delete, &__delete_fragment)
                            {
                                ::autumn_web::reexports::tracing::warn!(error = %__err, "auto-broadcast delete of old topic failed");
                            }
                        }
                    }

                    let (__target_id, __swap_strategy) = if __topic_changed {
                        (#container_expr, <#model_name as ::autumn_web::live::LiveFragment>::insert_swap())
                    } else {
                        let __strategy = if let ::core::option::Option::Some(__prev_id_val) = __prev_id {
                            if __prev_id_val != &__id {
                                ::autumn_web::htmx::OobSwap::Target(
                                    ::autumn_web::htmx::OobMethod::OuterHTML,
                                    ::std::format!("#{}", __prev_id_val),
                                )
                            } else {
                                ::autumn_web::htmx::OobSwap::OuterHTML
                            }
                        } else {
                            ::autumn_web::htmx::OobSwap::OuterHTML
                        };
                        (__id.as_str(), __strategy)
                    };

                    if let ::core::result::Result::Err(__err) = __channels
                        .broadcast()
                        .publish_oob(&__topic, __target_id, &__swap_strategy, &__fragment)
                    {
                        ::autumn_web::reexports::tracing::warn!(error = %__err, "auto-broadcast failed");
                    }
                }
            }
        };

        let delete = quote! {
            {
                let __record_ref = &__record;
                if let ::core::option::Option::Some(__channels) = ::autumn_web::__private::get_global_channels() {
                    let __topic = #topic_expr;
                    let __id = #delete_id_expr;
                    let __fragment = ::autumn_web::html! {};
                    if let ::core::result::Result::Err(__err) = __channels
                        .broadcast()
                        .publish_oob(&__topic, &__id, &::autumn_web::htmx::OobSwap::Delete, &__fragment)
                    {
                        ::autumn_web::reexports::tracing::warn!(error = %__err, "auto-broadcast failed");
                    }
                }
            }
        };

        (create, update, delete)
    } else {
        (quote! {}, quote! {}, quote! {})
    };

    let (enqueue_context_setup, enqueue_context_ref, finalize_context_setup, finalize_context_ref) =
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

            let prev_id_expr = if let Some(ref render_path) = config.broadcast_render {
                quote! { {
                    let __prev_fragment = #render_path(__record_ref);
                    ::autumn_web::htmx::extract_html_id(&__prev_fragment.into_string())
                } }
            } else {
                quote! { ::core::option::Option::Some(<#model_name as ::autumn_web::live::LiveFragment>::dom_id(__record_ref)) }
            };

            (
                quote! {
                    let (__autumn_previous_topic, __autumn_previous_id) = if let ::core::option::Option::Some(__record_val) = &__vh_before {
                        let __record_ref = __record_val;
                        let __prev_topic = #topic_expr;
                        let __prev_id = #prev_id_expr;
                        (::core::option::Option::Some(__prev_topic), __prev_id)
                    } else {
                        (::core::option::Option::None, ::core::option::Option::None)
                    };

                    let mut __autumn_ctx_val = ::autumn_web::reexports::serde_json::to_value(&ctx)
                        .map_err(|e| ::autumn_web::AutumnError::internal_server_error_msg(format!("serialize context: {e}")))?;

                    if let ::core::option::Option::Some(ref __prev_topic) = __autumn_previous_topic {
                        if let ::core::option::Option::Some(__map) = __autumn_ctx_val.as_object_mut() {
                            __map.insert(
                                "__autumn_previous_topic".to_string(),
                                ::autumn_web::reexports::serde_json::Value::String(__prev_topic.clone()),
                            );
                        }
                    }

                    if let ::core::option::Option::Some(ref __prev_id_val) = __autumn_previous_id {
                        if let ::core::option::Option::Some(__map) = __autumn_ctx_val.as_object_mut() {
                            __map.insert(
                                "__autumn_previous_id".to_string(),
                                ::autumn_web::reexports::serde_json::Value::String(__prev_id_val.clone()),
                            );
                        }
                    }
                },
                quote! { &__autumn_ctx_val },
                quote! {
                    let mut __autumn_finalized_ctx_val = ::autumn_web::reexports::serde_json::to_value(&ctx)
                        .map_err(|e| ::autumn_web::AutumnError::internal_server_error_msg(format!("serialize finalized context: {e}")))?;
                    if let ::core::option::Option::Some(ref __prev_topic) = __autumn_previous_topic {
                        if let ::core::option::Option::Some(__map) = __autumn_finalized_ctx_val.as_object_mut() {
                            __map.insert(
                                "__autumn_previous_topic".to_string(),
                                ::autumn_web::reexports::serde_json::Value::String(__prev_topic.clone()),
                            );
                        }
                    }
                    if let ::core::option::Option::Some(ref __prev_id) = __autumn_previous_id {
                        if let ::core::option::Option::Some(__map) = __autumn_finalized_ctx_val.as_object_mut() {
                            __map.insert(
                                "__autumn_previous_id".to_string(),
                                ::autumn_web::reexports::serde_json::Value::String(__prev_id.clone()),
                            );
                        }
                    }
                },
                quote! { &__autumn_finalized_ctx_val },
            )
        } else {
            (
                quote! {
                    let __autumn_previous_topic: ::core::option::Option<::std::string::String> = ::core::option::Option::None;
                    let __autumn_previous_id: ::core::option::Option<::std::string::String> = ::core::option::Option::None;
                },
                quote! { &ctx },
                quote! {},
                quote! { &ctx },
            )
        };

    // #3056: the durable runner also invalidates, before the user's
    // `after_*_commit` hook. This covers a crash between the commit and the
    // inline invalidation. A failure is logged and counted, but it does not
    // fail the row: a cache outage must not delay or dead-letter user hooks.
    let durable_invalidation = if config.declared_invalidation_edges {
        quote! {
            let _ = Self::invalidate_declared_caches_async().await;
        }
    } else {
        quote! {}
    };

    let hook_support_methods = if commit_hooks_enabled {
        quote! {
        #[doc(hidden)]
        fn __autumn_repository_commit_hook_key() -> &'static str {
            ::core::concat!(
                ::core::env!("CARGO_PKG_NAME"),
                "::",
                ::core::module_path!(),
                "::",
                ::core::stringify!(#table_ident),
                "::",
                ::core::stringify!(#model_name),
                "::",
                ::core::stringify!(#hooks_ident)
            )
        }

        #[doc(hidden)]
        fn __autumn_register_repository_commit_hooks() {
            static __AUTUMN_REGISTERED: ::std::sync::OnceLock<()> = ::std::sync::OnceLock::new();
            __AUTUMN_REGISTERED.get_or_init(|| {
                ::autumn_web::__private::register_repository_commit_hook_runner(
                    Self::__autumn_repository_commit_hook_key(),
                    |__ctx, __record| async move {
                        let mut __ctx: ::autumn_web::hooks::MutationContext =
                            ::autumn_web::reexports::serde_json::from_value(__ctx)
                                .map_err(|__error| {
                                    ::autumn_web::AutumnError::internal_server_error_msg(
                                        format!("deserialize repository create hook context: {__error}")
                                    )
                                })?;
                        let __record: #model_name =
                            #model_name::__autumn_commit_hook_from_value(__record)?;
                        #durable_invalidation
                        let __hooks =
                            <#hooks_ident as ::autumn_web::hooks::RepositoryHooksDefault>::autumn_default();
                        <#hooks_ident as ::autumn_web::hooks::MutationHooks>::after_create_commit(
                            &__hooks,
                            &mut __ctx,
                            &__record,
                        )
                        .await?;
                        #broadcast_create
                        Ok(())
                    },
                    |__ctx_val, __record| async move {
                        let mut __ctx: ::autumn_web::hooks::MutationContext =
                            ::autumn_web::reexports::serde_json::from_value(__ctx_val.clone())
                                .map_err(|__error| {
                                    ::autumn_web::AutumnError::internal_server_error_msg(
                                        format!("deserialize repository update hook context: {__error}")
                                    )
                                })?;
                        let __record: #model_name =
                            #model_name::__autumn_commit_hook_from_value(__record)?;
                        #durable_invalidation
                        let __hooks =
                            <#hooks_ident as ::autumn_web::hooks::RepositoryHooksDefault>::autumn_default();
                        <#hooks_ident as ::autumn_web::hooks::MutationHooks>::after_update_commit(
                            &__hooks,
                            &mut __ctx,
                            &__record,
                        )
                        .await?;
                        #broadcast_update
                        Ok(())
                    },
                    |__ctx, __record| async move {
                        let mut __ctx: ::autumn_web::hooks::MutationContext =
                            ::autumn_web::reexports::serde_json::from_value(__ctx)
                                .map_err(|__error| {
                                    ::autumn_web::AutumnError::internal_server_error_msg(
                                        format!("deserialize repository delete hook context: {__error}")
                                    )
                                })?;
                        let __record: #model_name =
                            #model_name::__autumn_commit_hook_from_value(__record)?;
                        #durable_invalidation
                        let __hooks =
                            <#hooks_ident as ::autumn_web::hooks::RepositoryHooksDefault>::autumn_default();
                        <#hooks_ident as ::autumn_web::hooks::MutationHooks>::after_delete_commit(
                            &__hooks,
                            &mut __ctx,
                            &__record,
                        )
                        .await?;
                        #broadcast_delete
                        Ok(())
                    },
                );
            });
        }
        }
    } else {
        quote! {}
    };

    let hook_inventory_registration = if commit_hooks_enabled {
        quote! {
            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::__private::RepositoryCommitHookDescriptor {
                    register: #pg_name::__autumn_register_repository_commit_hooks,
                }
            }
        }
    } else {
        quote! {}
    };

    let HookedSave { save_body } = emit_hooked_save(
        config,
        &HookedSaveInputs {
            cc_serialize,
            cc_after_insert,
        },
    );

    let HookedUpdate { update_body } = emit_hooked_update(
        config,
        &HookedUpdateInputs {
            enqueue_context_setup: &enqueue_context_setup,
            enqueue_context_ref: &enqueue_context_ref,
            finalize_context_setup: &finalize_context_setup,
            finalize_context_ref: &finalize_context_ref,
            cc_capture,
            cc_after_update,
        },
    );

    let HookedDelete { delete_body } = emit_hooked_delete(
        config,
        &HookedDeleteInputs {
            sd_filter,
            cc_serialize,
            cc_before_delete,
        },
    );

    let HookedInsertMany {
        save_many_body,
        save_many_skip_invalid_body,
    } = emit_hooked_insert_many(
        config,
        &HookedInsertManyInputs {
            validate_item_result,
            cc_serialize,
            cc_after_insert,
            cc_after_insert_chunk,
        },
    );

    let HookedMutateMany {
        update_many_body,
        delete_many_body,
        upsert_many_body,
    } = emit_hooked_mutate_many(
        config,
        &HookedMutateManyInputs {
            cascade,
            cc_serialize,
            cc_capture_many,
            cc_after_update_chunk,
            cc_before_delete_chunk,
        },
    )?;

    Ok(CrudBodies {
        struct_fields,
        clone_impl,
        extractor_init,
        save_body,
        update_body,
        delete_body,
        hook_support_methods,
        hook_inventory_registration,
        save_many_body,
        save_many_skip_invalid_body,
        update_many_body,
        delete_many_body,
        upsert_many_body,
    })
}
