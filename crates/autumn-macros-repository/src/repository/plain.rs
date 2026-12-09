//! Plain CRUD bodies: save, update and delete with no hooks.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use super::config::RepoConfig;
use super::crud::{CrudBodies, CrudBodiesInputs};
use super::history::vh_insert_ts;
use super::plain_bulk::{
    PlainInsertMany, PlainInsertManyInputs, PlainMutateMany, PlainMutateManyInputs,
    emit_plain_insert_many, emit_plain_mutate_many,
};
use super::position::cc_transaction_wrap;

pub(super) struct PlainSaveUpdate {
    pub(super) save_body: TokenStream,
    pub(super) update_body: TokenStream,
}

/// What [`emit_plain_save_update`] needs beyond [`RepoConfig`].
#[allow(clippy::struct_field_names)]
pub(super) struct PlainSaveUpdateInputs<'a> {
    /// Counter-cache token: `has`.
    pub(super) cc_has: &'a TokenStream,
    /// Counter-cache token: `serialize`.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache token: `capture`.
    pub(super) cc_capture: &'a TokenStream,
    /// Counter-cache token: `after insert`.
    pub(super) cc_after_insert: &'a TokenStream,
    /// Counter-cache token: `after update`.
    pub(super) cc_after_update: &'a TokenStream,
}

/// The single-row save and update bodies of [`emit_crud_bodies_plain`].
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_plain_save_update(
    config: &RepoConfig,
    inputs: &PlainSaveUpdateInputs<'_>,
) -> PlainSaveUpdate {
    let PlainSaveUpdateInputs {
        cc_has,
        cc_serialize,
        cc_capture,
        cc_after_insert,
        cc_after_update,
    } = *inputs;
    let cc_tx_wrap =
        |ret_ty: &TokenStream, body: &TokenStream| cc_transaction_wrap(cc_has, ret_ty, body);
    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");

    // #1325: transactional variants for the two transaction-free `save`
    // arms. Emitted behind the `const HAS_COUNTER_CACHES` guard, so they are
    // dead code for a model with no counter cache and the single-statement
    // insert below each one is reached unchanged.
    let cc_save_tenant_wrap = cc_tx_wrap(
        &quote! { #model_name },
        &quote! {
            #cc_serialize
            let record = if let ::core::option::Option::Some(ref t) = tenant_id {
                ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                    .values(::autumn_web::tenancy::TenantInsertable::tenant_values(new.clone(), t))
                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                    .await
            } else {
                ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                    .values(new.clone())
                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                    .await
            }
            .map_err(::autumn_web::AutumnError::from)?;
            #cc_after_insert
            Ok(record)
        },
    );
    let cc_save_plain_wrap = cc_tx_wrap(
        &quote! { #model_name },
        &quote! {
            #cc_serialize
            let record = ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                .values(new.clone())
                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                .await
                .map_err(::autumn_web::AutumnError::from)?;
            #cc_after_insert
            Ok(record)
        },
    );

    let save_body = if config.tenant_scoped && config.versioned {
        let vh_insert = vh_insert_ts(
            table_name,
            "insert",
            false,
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
            let tenant_id = if self.across_tenants {
                ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
            } else {
                let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let mut conn = self.__autumn_acquire_conn().await?;
            ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| async move {
                #cc_serialize
                let record = if let ::core::option::Option::Some(ref t) = tenant_id {
                    ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                        .values(::autumn_web::tenancy::TenantInsertable::tenant_values(new.clone(), t))
                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                        .await
                } else {
                    ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                        .values(new.clone())
                        .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                        .await
                }
                .map_err(::autumn_web::AutumnError::from)?;
                #vh_insert
                #cc_after_insert
                Ok(record)
            }.scope_boxed())
            .await
        }
    } else if config.tenant_scoped {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            let tenant_id = if self.across_tenants {
                ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
            } else {
                let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let mut conn = self.__autumn_acquire_conn().await?;
            #cc_save_tenant_wrap
        }
    } else if config.versioned {
        let vh_insert = vh_insert_ts(
            table_name,
            "insert",
            false,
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
            let mut conn = self.__autumn_acquire_conn().await?;
            ::autumn_web::__private::scoped_transaction::<_, ::autumn_web::AutumnError, _, _>(&mut *conn, |conn| async move {
                #cc_serialize
                let record = ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                    .values(new.clone())
                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                #vh_insert
                #cc_after_insert
                Ok(record)
            }.scope_boxed())
            .await
        }
    } else {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            let mut conn = self.__autumn_acquire_conn().await?;
            #cc_save_plain_wrap
        }
    };

    // #1801: opt-in merged-model validation on the no-hooks update path.
    //
    // `#knob_validate_current` is spliced into branches where `current`, the
    // loaded row, is already in scope: it borrows the row, validates the merged
    // model via `from_patch`, and discards the draft — only the 422 side effect
    // is wanted, and the blind write below is unchanged.
    // `#knob_load_and_validate` and `#knob_load_and_validate_tenant` go into the
    // otherwise-blind no-lock sub-branches: each SELECTs the current row, only
    // when the knob is set, then validates. The tenant variant is used in the
    // tenant-scoped blind branch so its SELECT matches that branch's
    // tenant-filtered UPDATE and the sibling version-checked load; otherwise a
    // cross-tenant `id` would load a foreign row and surface 422 instead of 404.
    // All expand to nothing when the knob is off.
    //
    // Normalize-vs-persist asymmetry: `from_patch` normalizes the merged model
    // before validating, but the blind path deliberately persists the
    // un-normalized `changes.__to_changeset()`, since only the 422 is kept. A
    // value that passes only because normalization cleaned it up is stored raw.
    // This is a known limitation of the opt-in blind path; the hooked/#1804 path
    // persists the normalized draft.
    //
    // Concurrency: this merged validation is point-in-time against a non-locked
    // snapshot — a plain SELECT, no `FOR UPDATE`. It reliably rejects a single
    // request that is invalid once merged (the #1801 acceptance criterion), but
    // gives no serializable cross-field invariant under concurrent partial
    // writes: two requests can each validate against the same old row and then
    // persist a combination the validator would reject. That matches the blind
    // path's non-transactional, last-write-wins-per-column semantics. Callers
    // needing atomic cross-field enforcement should use a versioned or
    // `hooks = ...` repository, whose update runs `SELECT ... FOR UPDATE` inside
    // the mutation transaction.
    let draft_ext_trait = format_ident!("{}DraftExt", model_name);
    let knob_validate_current = if config.validate_on_update_fetch {
        quote! {
            { let _ = <::autumn_web::hooks::UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&current, changes)?; }
        }
    } else {
        quote! {}
    };
    // Shared not-found→404 tail spliced into both merged-validation knobs
    // (non-tenant and tenant): map any load error to an `AutumnError` and
    // turn a missing row into the correct 404 rather than a foreign-row 422.
    // `#model_name` and `id` are in scope here (same fn), so the interpolated
    // tokens match what was previously inlined identically in both knobs.
    let not_found_to_404 = quote! {
        .optional()
        .map_err(::autumn_web::AutumnError::from)?
        .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
            format!("{} with id {} not found", stringify!(#model_name), id)
        ))
    };
    // Both no-lock update branches now run their statement through
    // `cc_tx_wrap`, whose body is spliced inside a transaction closure where
    // the connection is a `&mut RuntimeConnection` named `conn`. There is no
    // longer a `&mut conn` variant of these knobs — the two spellings that
    // used to exist side by side were the same query, the same 404 mapping
    // and the same draft validation, differing only in how they named the
    // connection.
    let knob_load_and_validate_in_tx = if config.validate_on_update_fetch {
        quote! {
            let __merged_current = #table_ident::table.find(id)
                .select(#model_name::as_select()).first::<#model_name>(conn)
                .await
                #not_found_to_404 ?;
            { let _ = <::autumn_web::hooks::UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&__merged_current, changes)?; }
        }
    } else {
        quote! {}
    };
    // Tenant-scoped variant: mirror the branch's own UPDATE and sibling load,
    // which filter by `#table_ident::tenant_id.eq(t)` when a tenant is in scope
    // and fall back to the bare PK lookup only for across-tenants queries.
    let knob_load_and_validate_tenant_in_tx = if config.validate_on_update_fetch {
        quote! {
            let __merged_current = if let ::core::option::Option::Some(ref t) = tenant_id {
                #table_ident::table.find(id).filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select()).first::<#model_name>(conn).await
            } else {
                #table_ident::table.find(id).select(#model_name::as_select()).first::<#model_name>(conn).await
            }
            #not_found_to_404 ?;
            { let _ = <::autumn_web::hooks::UpdateDraft<#model_name> as #draft_ext_trait>::from_patch(&__merged_current, changes)?; }
        }
    } else {
        quote! {}
    };

    // #1325: transactional variants for the two transaction-free `update`
    // branches (the no-lock-version fast path, tenant-scoped and plain).
    // Both re-do the same single `UPDATE`, wrapped so the counter moves in
    // the same transaction; behind the `const HAS_COUNTER_CACHES` guard they
    // are dead code for every model without a counter cache.
    let cc_update_tenant_wrap = cc_tx_wrap(
        &quote! { #model_name },
        &quote! {
            #cc_capture
            #knob_load_and_validate_tenant_in_tx
            let mut diesel_changeset = changes.__to_changeset();
            if let ::core::option::Option::Some(ref t) = tenant_id {
                use ::autumn_web::repository::CanSetTenantId as _;
                diesel_changeset.set_tenant_id(t.clone());
            }
            let update_target = #table_ident::table.find(id);
            let record = if let ::core::option::Option::Some(ref t) = tenant_id {
                ::autumn_web::reexports::diesel::update(update_target.filter(#table_ident::tenant_id.eq(t)))
                    .set(diesel_changeset)
                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                    .await
            } else {
                ::autumn_web::reexports::diesel::update(update_target)
                    .set(diesel_changeset)
                    .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                    .await
            }
            .map_err(::autumn_web::AutumnError::from)?;
            #cc_after_update
            Ok(record)
        },
    );
    let cc_update_plain_wrap = cc_tx_wrap(
        &quote! { #model_name },
        &quote! {
            #cc_capture
            #knob_load_and_validate_in_tx
            let diesel_changeset = changes.__to_changeset();
            let update_target = #table_ident::table.find(id);
            let record = ::autumn_web::reexports::diesel::update(update_target)
                .set(diesel_changeset)
                .returning(#model_name::as_select())
                .get_result::<#model_name>(conn)
                .await
                .map_err(::autumn_web::AutumnError::from)?;
            #cc_after_update
            Ok(record)
        },
    );
    let update_body = if config.tenant_scoped && config.versioned {
        let vh_insert = vh_insert_ts(
            table_name,
            "update",
            false,
            &quote! { record },
            Some(&quote! { current }),
            &quote! { conn },
            model_name,
            config.ledgered,
        );
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _, CanSetTenantId as _};
            let tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let mut conn = self.__autumn_acquire_conn().await?;
            ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                async move {
                    #cc_capture
                    let load_query = #table_ident::table.find(id);
                    let current = if let ::core::option::Option::Some(expected_version) =
                        changes.__autumn_lock_version_expected()
                    {
                        let c = if let ::core::option::Option::Some(ref t) = tenant_id {
                            ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).first::<#model_name>(conn).await
                        } else {
                            ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                        }
                        .optional()
                        .map_err(::autumn_web::AutumnError::from)?
                        .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {} not found", stringify!(#model_name), id)
                        ))?;
                        if let ::core::option::Option::Some(actual_version) = c.__autumn_lock_version_actual() {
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
                        c
                    } else {
                        if let ::core::option::Option::Some(ref t) = tenant_id {
                            ::autumn_web::maybe_for_update!(load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).first::<#model_name>(conn).await
                        } else {
                            ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                        }
                        .optional()
                        .map_err(::autumn_web::AutumnError::from)?
                        .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {} not found", stringify!(#model_name), id)
                        ))?
                    };
                    #knob_validate_current
                    let mut diesel_changeset = changes.__to_changeset();
                    if let ::core::option::Option::Some(ref t) = tenant_id {
                        diesel_changeset.set_tenant_id(t.clone());
                    }
                    let update_target = #table_ident::table.find(id);
                    let record = if let ::core::option::Option::Some(ref t) = tenant_id {
                        ::autumn_web::reexports::diesel::update(update_target.filter(#table_ident::tenant_id.eq(t)))
                            .set(diesel_changeset)
                            .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                            .await
                    } else {
                        ::autumn_web::reexports::diesel::update(update_target)
                            .set(diesel_changeset)
                            .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                            .await
                    }
                    .map_err(::autumn_web::AutumnError::from)?;
                    #vh_insert
                    #cc_after_update
                    Ok(record)
                }
                .scope_boxed()
            })
            .await
        }
    } else if config.tenant_scoped {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};
            let tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let mut conn = self.__autumn_acquire_conn().await?;

            if let ::core::option::Option::Some(expected_version) =
                changes.__autumn_lock_version_expected()
            {
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;

                ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                    async move {
                        #cc_capture
                        // SELECT FOR UPDATE grabs an exclusive row lock so
                        // no concurrent writer can commit between our
                        // version check and the UPDATE below.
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

                        #knob_validate_current
                        let mut diesel_changeset = changes.__to_changeset();
                        if let ::core::option::Option::Some(ref t) = tenant_id {
                            use ::autumn_web::repository::CanSetTenantId as _;
                            diesel_changeset.set_tenant_id(t.clone());
                        }
                        let update_target = #table_ident::table.find(id);
                        let record = if let ::core::option::Option::Some(ref t) = tenant_id {
                            ::autumn_web::reexports::diesel::update(update_target.filter(#table_ident::tenant_id.eq(t)))
                                .set(diesel_changeset)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                        } else {
                            ::autumn_web::reexports::diesel::update(update_target)
                                .set(diesel_changeset)
                                .returning(#model_name::as_select()).get_result::<#model_name>(conn)
                                .await
                        }
                        .map_err(::autumn_web::AutumnError::from)?;
                        #cc_after_update
                        Ok(record)
                    }
                    .scope_boxed()
                })
                .await
            } else {
                #cc_update_tenant_wrap
            }
        }
    } else if config.versioned {
        let vh_insert = vh_insert_ts(
            table_name,
            "update",
            false,
            &quote! { record },
            Some(&quote! { current }),
            &quote! { conn },
            model_name,
            config.ledgered,
        );
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};
            let mut conn = self.__autumn_acquire_conn().await?;

            ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                async move {
                    #cc_capture
                    let load_query = #table_ident::table.find(id);
                    let current = if let ::core::option::Option::Some(expected_version) =
                        changes.__autumn_lock_version_expected()
                    {
                        let c = ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                            .optional()
                            .map_err(::autumn_web::AutumnError::from)?
                            .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                format!("{} with id {} not found", stringify!(#model_name), id)
                            ))?;
                        if let ::core::option::Option::Some(actual_version) =
                            c.__autumn_lock_version_actual()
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
                        c
                    } else {
                        ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                            .optional()
                            .map_err(::autumn_web::AutumnError::from)?
                            .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                format!("{} with id {} not found", stringify!(#model_name), id)
                            ))?
                    };
                    #knob_validate_current
                    let diesel_changeset = changes.__to_changeset();
                    let update_target = #table_ident::table.find(id);
                    let record = ::autumn_web::reexports::diesel::update(update_target)
                        .set(diesel_changeset)
                        .returning(#model_name::as_select())
                        .get_result::<#model_name>(conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                    #vh_insert
                    #cc_after_update
                    Ok(record)
                }
                .scope_boxed()
            })
            .await
        }
    } else {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::repository::{AutumnLockVersionModelExt as _, AutumnLockVersionUpdateExt as _};
            let mut conn = self.__autumn_acquire_conn().await?;

            if let ::core::option::Option::Some(expected_version) =
                changes.__autumn_lock_version_expected()
            {
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;

                ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                    async move {
                        #cc_capture
                        let load_query = #table_ident::table.find(id);
                        let current = ::autumn_web::maybe_for_update!(load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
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

                        #knob_validate_current
                        let diesel_changeset = changes.__to_changeset();
                        let update_target = #table_ident::table.find(id);
                        let record = ::autumn_web::reexports::diesel::update(update_target)
                            .set(diesel_changeset)
                            .returning(#model_name::as_select())
                            .get_result::<#model_name>(conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?;
                        #cc_after_update
                        Ok(record)
                    }
                    .scope_boxed()
                })
                .await
            } else {
                #cc_update_plain_wrap
            }
        }
    };

    PlainSaveUpdate {
        save_body,
        update_body,
    }
}

pub(super) struct PlainDelete {
    pub(super) delete_body: TokenStream,
}

/// What [`emit_plain_delete`] needs beyond [`RepoConfig`].
pub(super) struct PlainDeleteInputs<'a> {
    /// Counter-cache token: `has`.
    pub(super) cc_has: &'a TokenStream,
    /// Counter-cache token: `before delete`.
    pub(super) cc_before_delete: &'a TokenStream,
}

/// The single-row delete body of [`emit_crud_bodies_plain`].
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_plain_delete(
    config: &RepoConfig,
    inputs: &PlainDeleteInputs<'_>,
) -> PlainDelete {
    let PlainDeleteInputs {
        cc_has,
        cc_before_delete,
    } = *inputs;
    let cc_tx_wrap =
        |ret_ty: &TokenStream, body: &TokenStream| cc_transaction_wrap(cc_has, ret_ty, body);
    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");

    // #1325: transactional twins of the four transaction-free
    // `delete_by_id` arms (tenant/plain x soft/hard). Each decrements the
    // counter-cached parents *before* its own delete statement, so the two
    // commit or roll back together; behind the `const HAS_COUNTER_CACHES`
    // guard they are dead code for every model without a counter cache.
    let cc_delete_tenant_soft_wrap = cc_tx_wrap(
        &quote! { () },
        &quote! {
            #cc_before_delete
            let delete_query = #table_ident::table.find(id).filter(#table_ident::deleted_at.is_null());
            let __count = if let ::core::option::Option::Some(ref t) = tenant_id {
                ::autumn_web::reexports::diesel::update(delete_query.filter(#table_ident::tenant_id.eq(t)))
                    .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                    .execute(conn)
                    .await
            } else {
                ::autumn_web::reexports::diesel::update(delete_query)
                    .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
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
    let cc_delete_tenant_hard_wrap = cc_tx_wrap(
        &quote! { () },
        &quote! {
            #cc_before_delete
            let delete_query = #table_ident::table.find(id);
            let __count = if let ::core::option::Option::Some(ref t) = tenant_id {
                ::autumn_web::reexports::diesel::delete(delete_query.filter(#table_ident::tenant_id.eq(t)))
                    .execute(conn)
                    .await
            } else {
                ::autumn_web::reexports::diesel::delete(delete_query)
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
    let cc_delete_soft_wrap = cc_tx_wrap(
        &quote! { () },
        &quote! {
            #cc_before_delete
            let delete_query = #table_ident::table.find(id).filter(#table_ident::deleted_at.is_null());
            let __count = ::autumn_web::reexports::diesel::update(delete_query)
                .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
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
    let cc_delete_hard_wrap = cc_tx_wrap(
        &quote! { () },
        &quote! {
            #cc_before_delete
            let delete_query = #table_ident::table.find(id);
            let __count = ::autumn_web::reexports::diesel::delete(delete_query)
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
    let delete_body = if config.tenant_scoped {
        let tenant_id_setup = quote! {
            let tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::tenancy::CURRENT_TENANT.try_with(|t| t.clone()).ok().flatten()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
        };
        if config.soft_delete && config.versioned {
            let vh_insert = vh_insert_ts(
                table_name,
                "delete",
                false,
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
                #tenant_id_setup
                let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
                let mut conn = self.__autumn_acquire_conn().await?;
                ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| async move {
                    #cc_before_delete
                    let load_query = #table_ident::table.find(id).filter(#table_ident::deleted_at.is_null());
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
                    let delete_query = #table_ident::table.find(id).filter(#table_ident::deleted_at.is_null());
                    let __count = if let ::core::option::Option::Some(ref t) = tenant_id {
                        ::autumn_web::reexports::diesel::update(delete_query.filter(#table_ident::tenant_id.eq(t)))
                            .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                            .execute(conn)
                            .await
                    } else {
                        ::autumn_web::reexports::diesel::update(delete_query)
                            .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                            .execute(conn)
                            .await
                    }
                    .map_err(::autumn_web::AutumnError::from)?;
                    if __count == 0 {
                        return Err(::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {} not found", stringify!(#model_name), id)
                        ));
                    }
                    #vh_insert
                    Ok(())
                }.scope_boxed())
                .await
            }
        } else if config.soft_delete {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                #tenant_id_setup
                let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
                let mut conn = self.__autumn_acquire_conn().await?;
                #cc_delete_tenant_soft_wrap
            }
        } else if config.versioned {
            let vh_insert = vh_insert_ts(
                table_name,
                "delete",
                false,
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
                #tenant_id_setup
                let mut conn = self.__autumn_acquire_conn().await?;
                ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| async move {
                    #cc_before_delete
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
                    let delete_query = #table_ident::table.find(id);
                    let __count = if let ::core::option::Option::Some(ref t) = tenant_id {
                        ::autumn_web::reexports::diesel::delete(delete_query.filter(#table_ident::tenant_id.eq(t)))
                            .execute(conn)
                            .await
                    } else {
                        ::autumn_web::reexports::diesel::delete(delete_query)
                            .execute(conn)
                            .await
                    }
                    .map_err(::autumn_web::AutumnError::from)?;
                    if __count == 0 {
                        return Err(::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {} not found", stringify!(#model_name), id)
                        ));
                    }
                    #vh_insert
                    Ok(())
                }.scope_boxed())
                .await
            }
        } else {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                #tenant_id_setup
                let mut conn = self.__autumn_acquire_conn().await?;
                #cc_delete_tenant_hard_wrap
            }
        }
    } else if config.soft_delete {
        if config.versioned {
            let vh_insert = vh_insert_ts(
                table_name,
                "delete",
                false,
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
                let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
                let mut conn = self.__autumn_acquire_conn().await?;
                ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| async move {
                    #cc_before_delete
                    let record = ::autumn_web::maybe_for_update!(#table_ident::table.find(id)
                        .filter(#table_ident::deleted_at.is_null()).select(#model_name::as_select()))

                        .first::<#model_name>(conn)
                        .await
                        .optional()
                        .map_err(::autumn_web::AutumnError::from)?
                        .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {} not found", stringify!(#model_name), id)
                        ))?;
                    let __count = ::autumn_web::reexports::diesel::update(
                        #table_ident::table.find(id).filter(#table_ident::deleted_at.is_null())
                    )
                        .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                        .execute(conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                    if __count == 0 {
                        return Err(::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {} not found", stringify!(#model_name), id)
                        ));
                    }
                    #vh_insert
                    Ok(())
                }.scope_boxed())
                .await
            }
        } else {
            quote! {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
                let mut conn = self.__autumn_acquire_conn().await?;
                #cc_delete_soft_wrap
            }
        }
    } else if config.versioned {
        let vh_insert = vh_insert_ts(
            table_name,
            "delete",
            false,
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
            let mut conn = self.__autumn_acquire_conn().await?;
            ::autumn_web::__private::scoped_immediate_transaction::<_, ::autumn_web::AutumnError, _>(&mut *conn, |conn| async move {
                #cc_before_delete
                let record = ::autumn_web::maybe_for_update!(#table_ident::table.find(id).select(#model_name::as_select()))

                    .first::<#model_name>(conn)
                    .await
                    .optional()
                    .map_err(::autumn_web::AutumnError::from)?
                    .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                        format!("{} with id {} not found", stringify!(#model_name), id)
                    ))?;
                let __count = ::autumn_web::reexports::diesel::delete(#table_ident::table.find(id))
                    .execute(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                if __count == 0 {
                    return Err(::autumn_web::AutumnError::not_found_msg(
                        format!("{} with id {} not found", stringify!(#model_name), id)
                    ));
                }
                #vh_insert
                Ok(())
            }.scope_boxed())
            .await
        }
    } else {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            let mut conn = self.__autumn_acquire_conn().await?;
            #cc_delete_hard_wrap
        }
    };

    PlainDelete { delete_body }
}

/// The no-hooks arm of [`emit_crud_bodies`]: the zero-cost path.
///
/// Unlike the hooked arm this one cannot fail: no `broadcast_topic` is parsed
/// on this path, so there is no `compile_error!` to return.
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
pub(super) fn emit_crud_bodies_plain(
    config: &RepoConfig,
    inputs: &CrudBodiesInputs<'_>,
) -> CrudBodies {
    let CrudBodiesInputs {
        pg_name,
        read_route_init,
        validate_row_result,
        cascade,
        cc_has,
        cc_serialize,
        cc_capture,
        cc_capture_many,
        cc_after_insert,
        cc_after_insert_chunk,
        cc_after_update,
        cc_after_update_chunk,
        cc_after_upsert_chunk,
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

    // ── No hooks: existing zero-cost path ─────────────

    let struct_fields = quote! {
        pool: ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
            ::autumn_web::RuntimeConnection,
        >,
        #tenant_struct_field
        #shards_struct_field
        /// Read-routing snapshot for generated read-only methods (#971).
        __autumn_read_route: ::autumn_web::repository::ReadRoute,
        /// Statement timeout to apply on every connection checkout (ms). 0 = no limit.
        __autumn_statement_timeout_ms: u64,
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
        let __autumn_timeout_ms: u64 = _parts
            .extensions
            .get::<::autumn_web::db::StatementTimeout>()
            .map(|t| ::std::convert::TryFrom::try_from(t.0.as_millis()).unwrap_or(u64::MAX))
            .or_else(|| state.statement_timeout().map(|d| ::std::convert::TryFrom::try_from(d.as_millis()).unwrap_or(u64::MAX)))
            .unwrap_or(0u64)
            .min(__AUTUMN_PG_TIMEOUT_MAX_MS);
        let __autumn_slow_threshold = state.slow_query_threshold();
        let __autumn_route: ::std::option::Option<::std::string::String> = _parts
            .extensions
            .get::<::autumn_web::reexports::axum::extract::MatchedPath>()
            .map(|p| p.as_str().to_owned());
        #read_route_init
    };

    let extractor_init = quote! {
        #timeout_route_init
        Ok(#pg_name {
            pool,
            #tenant_init_field
            #shards_none_field
            __autumn_read_route,
            __autumn_statement_timeout_ms: __autumn_timeout_ms,
            __autumn_slow_threshold,
            __autumn_route,
            #bcast_field_some_state
        })
    };

    let PlainSaveUpdate {
        save_body,
        update_body,
    } = emit_plain_save_update(
        config,
        &PlainSaveUpdateInputs {
            cc_has,
            cc_serialize,
            cc_capture,
            cc_after_insert,
            cc_after_update,
        },
    );

    let PlainDelete { delete_body } = emit_plain_delete(
        config,
        &PlainDeleteInputs {
            cc_has,
            cc_before_delete,
        },
    );

    let PlainInsertMany {
        save_many_body,
        save_many_skip_invalid_body,
    } = emit_plain_insert_many(
        config,
        &PlainInsertManyInputs {
            validate_row_result,
            cc_serialize,
            cc_after_insert,
            cc_after_insert_chunk,
        },
    );

    let PlainMutateMany {
        update_many_body,
        delete_many_body,
        upsert_many_body,
    } = emit_plain_mutate_many(
        config,
        &PlainMutateManyInputs {
            cascade,
            cc_serialize,
            cc_capture_many,
            cc_after_update_chunk,
            cc_after_upsert_chunk,
            cc_before_delete_chunk,
        },
    );

    CrudBodies {
        struct_fields,
        clone_impl,
        extractor_init,
        save_body,
        update_body,
        delete_body,
        hook_support_methods: quote! {},
        hook_inventory_registration: quote! {},
        save_many_body,
        save_many_skip_invalid_body,
        update_many_body,
        delete_many_body,
        upsert_many_body,
    }
}
