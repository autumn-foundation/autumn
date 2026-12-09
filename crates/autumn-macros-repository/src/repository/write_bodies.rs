//! Emit the seven write-method bodies.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use super::config::{DependentAction, DependentSpec, RepoConfig};
use super::history::vh_insert_ts;
use super::naming::{generate_topic_format, generate_topic_ref, to_snake_case};

/// The seven write-method bodies, under the names `repository_macro` gives them.
// The shared `_body` suffix is the point: the fields carry the caller's own
// local names, so the moved code needs no renaming (clippy::struct_field_names).
#[allow(clippy::struct_field_names)]
pub(super) struct WriteBodies {
    pub(super) save_body: TokenStream,
    pub(super) update_body: TokenStream,
    pub(super) delete_body: TokenStream,
    pub(super) save_many_body: TokenStream,
    pub(super) save_many_skip_invalid_body: TokenStream,
    pub(super) update_many_body: TokenStream,
    pub(super) delete_many_body: TokenStream,
}

/// What `emit_write_bodies` needs beyond the bodies and [`RepoConfig`].
pub(super) struct WriteBodyInputs<'a> {
    /// The soft-delete `WHERE deleted_at IS NULL` fragment, or nothing.
    pub(super) sd_filter: &'a TokenStream,
    /// Rejects an `across_tenants()` write on a sharded, tenant-scoped repo.
    pub(super) cross_shard_write_guard: &'a TokenStream,
    /// Counter-cache: serialize a self-referencing write before any row lock.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache: decrement the parent before a row is deleted.
    pub(super) cc_before_delete: &'a TokenStream,
    /// Validation spliced ahead of a single-row insert.
    pub(super) validate_insert_new: &'a TokenStream,
    /// Validation spliced ahead of each row of a bulk insert.
    pub(super) validate_insert_each_row: &'a TokenStream,
}

/// Wrap the write bodies with the cascade, commit-hook and broadcast layers.
///
/// `Err` carries the `compile_error!` a bad `broadcast_topic` produces, which
/// `repository_macro` returns as its whole expansion, exactly as it did when
/// this code was inline.
///
/// Three concerns rewrite the same seven bodies one after another, so they move
/// together: the `dependent(...)` cascade (#1369), the commit-hook envelope and
/// the inline broadcast tokens a `broadcasts` repository gets when it declares
/// no commit hooks. Each layer reads the previous layer's output, which is why
/// the bodies arrive and leave as one [`WriteBodies`] value.
// The same grandfathered allows `repository_macro` carries: this body was
// lifted out of it verbatim, so the lint surface moved with the code.
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_write_bodies(
    config: &RepoConfig,
    bodies: WriteBodies,
    inputs: &WriteBodyInputs<'_>,
) -> Result<WriteBodies, TokenStream> {
    let WriteBodies {
        save_body,
        update_body,
        delete_body,
        save_many_body,
        save_many_skip_invalid_body,
        update_many_body,
        delete_many_body,
    } = bodies;
    let WriteBodyInputs {
        sd_filter,
        cross_shard_write_guard,
        cc_serialize,
        cc_before_delete,
        validate_insert_new,
        validate_insert_each_row,
    } = *inputs;

    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;

    // ── #1369: transactional dependent cascade for delete_by_id ──────
    //
    // When the repository declares `dependent(...)` associations, override the
    // default `delete_body` with one that opens a transaction, loads and locks the
    // parent, applies every declared dependent action to the children on that same
    // connection, then deletes the parent. Any error rolls the whole graph back,
    // and children are removed or nullified first, so no FK violation or orphan
    // can occur.
    //
    // Computed before the `cross_shard_write_guard` tuple below, so the guard is
    // prepended here too: on a sharded, tenant-scoped repo an `across_tenants()`
    // delete is rejected rather than cascading across shards from one routed
    // connection (#1592/#1664/#1687) — a cascade must not silently skip children
    // on other shards.
    let delete_body = {
        // #1738: the parent-side cascade body is shared between the
        // repository-attribute form (compile-time `dependent(...)`) and the
        // model-declared form (`#[has_many(dependent = ...)]`, dispatched at run
        // time via `Model::dependents()`). The parent load, mutation, hook, and
        // version tokens below are identical for both; only the per-child cascade
        // calls differ — a compile-time list against a runtime
        // `RuntimeDependentSpec` slice — so those are passed into
        // `assemble_cascade_body`. The parent's own delete kind drives the child
        // `destroy` cascade (#1369 P1): a soft-delete child is soft-deleted only
        // alongside a soft-deleted parent, and a hard-deleted parent hard-deletes
        // its children.
        let parent_soft_lit = if config.soft_delete {
            quote! { true }
        } else {
            quote! { false }
        };

        let tenant_id_setup = if config.tenant_scoped {
            quote! {
                let tenant_id = if self.across_tenants {
                    ::core::option::Option::None
                } else {
                    let t = ::autumn_web::tenancy::CURRENT_TENANT
                        .try_with(|t| t.clone()).ok().flatten()
                        .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg(
                            "Query scoped to tenant, but no tenant context was established"
                        ))?;
                    ::core::option::Option::Some(t)
                };
            }
        } else {
            quote! {}
        };

        // The parent record is loaded (and row-locked via `for_update`) to run
        // the not-found check and to feed the before_delete hook / version
        // history / commit-hook payload. When the parent has none of those, the
        // load still runs (lock + not-found) but the binding is discarded so a
        // hook-free parent emits no unused binding.
        let parent_needs_record =
            config.hooks_type.is_some() || config.versioned || commit_hooks_enabled;
        let parent_record_bind = if parent_needs_record {
            quote! { record }
        } else {
            quote! { _record }
        };
        let parent_load = if config.tenant_scoped {
            quote! {
                let __load_query = #table_ident::table.find(id) #sd_filter;
                let #parent_record_bind = if let ::core::option::Option::Some(ref t) = tenant_id {
                    ::autumn_web::maybe_for_update!(__load_query.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select())).first::<#model_name>(conn).await
                } else {
                    ::autumn_web::maybe_for_update!(__load_query.select(#model_name::as_select())).first::<#model_name>(conn).await
                }
                .optional()
                .map_err(::autumn_web::AutumnError::from)?
                .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                    format!("{} with id {} not found", stringify!(#model_name), id)
                ))?;
            }
        } else {
            quote! {
                let #parent_record_bind = ::autumn_web::maybe_for_update!(#table_ident::table.find(id) #sd_filter.select(#model_name::as_select()))

                    .first::<#model_name>(conn)
                    .await
                    .optional()
                    .map_err(::autumn_web::AutumnError::from)?
                    .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                        format!("{} with id {} not found", stringify!(#model_name), id)
                    ))?;
            }
        };

        let parent_mutation = if config.soft_delete {
            let tenant_scoped_update = if config.tenant_scoped {
                quote! {
                    let __count = if let ::core::option::Option::Some(ref t) = tenant_id {
                        ::autumn_web::reexports::diesel::update(
                            #table_ident::table.find(id)
                                .filter(#table_ident::deleted_at.is_null())
                                .filter(#table_ident::tenant_id.eq(t))
                        )
                            .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                            .execute(conn).await
                    } else {
                        ::autumn_web::reexports::diesel::update(
                            #table_ident::table.find(id).filter(#table_ident::deleted_at.is_null())
                        )
                            .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                            .execute(conn).await
                    }
                    .map_err(::autumn_web::AutumnError::from)?;
                }
            } else {
                quote! {
                    let __count = ::autumn_web::reexports::diesel::update(
                        #table_ident::table.find(id).filter(#table_ident::deleted_at.is_null())
                    )
                        .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                        .execute(conn).await
                        .map_err(::autumn_web::AutumnError::from)?;
                }
            };
            quote! {
                let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
                #tenant_scoped_update
                if __count == 0 {
                    return Err(::autumn_web::AutumnError::not_found_msg(
                        format!("{} with id {} not found", stringify!(#model_name), id)
                    ));
                }
            }
        } else {
            let delete_stmt = if config.tenant_scoped {
                quote! {
                    let __count = if let ::core::option::Option::Some(ref t) = tenant_id {
                        ::autumn_web::reexports::diesel::delete(
                            #table_ident::table.find(id).filter(#table_ident::tenant_id.eq(t))
                        ).execute(conn).await
                    } else {
                        ::autumn_web::reexports::diesel::delete(#table_ident::table.find(id))
                            .execute(conn).await
                    }
                    .map_err(::autumn_web::AutumnError::from)?;
                }
            } else {
                quote! {
                    let __count = ::autumn_web::reexports::diesel::delete(#table_ident::table.find(id))
                        .execute(conn).await
                        .map_err(::autumn_web::AutumnError::from)?;
                }
            };
            quote! {
                #delete_stmt
                if __count == 0 {
                    return Err(::autumn_web::AutumnError::not_found_msg(
                        format!("{} with id {} not found", stringify!(#model_name), id)
                    ));
                }
            }
        };

        let parent_before_delete = if config.hooks_type.is_some() {
            quote! { self.hooks.before_delete(&mut ctx, &record).await?; }
        } else {
            quote! {}
        };
        let parent_vh = if config.versioned {
            vh_insert_ts(
                table_name,
                "delete",
                true,
                &quote! { record },
                None,
                &quote! { conn },
                model_name,
                config.ledgered,
            )
        } else {
            quote! {}
        };
        let (parent_register, parent_idempotency_setup, parent_commit_enqueue, _parent_kick) =
            if commit_hooks_enabled {
                (
                    quote! { Self::__autumn_register_repository_commit_hooks(); },
                    quote! {
                        let mut __autumn_commit_hook_discriminator: ::core::option::Option<::std::string::String> =
                            ::core::option::Option::None;
                        if let ::core::option::Option::Some(__autumn_idempotency) = &self.idempotency {
                            ctx.set_idempotency_key(__autumn_idempotency.scoped_key());
                            __autumn_commit_hook_discriminator =
                                ::core::option::Option::Some(__autumn_idempotency.next_mutation_discriminator());
                        }
                    },
                    quote! {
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
                    },
                    quote! { ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool); },
                )
            } else {
                (quote! {}, quote! {}, quote! {}, quote! {})
            };

        // `ctx` is referenced by the before_delete hook, the version-history
        // writer, and the commit-hook enqueue/idempotency setup — declare it and
        // import the hooks types only when at least one is present, so a
        // hook-free, unversioned parent (dependents only) emits no unused
        // import/binding. `mut` is only required when it is written (hook or
        // idempotency setup); version-history reads it immutably.
        let parent_ctx_needed = parent_needs_record;
        let parent_ctx_mut = config.hooks_type.is_some() || commit_hooks_enabled;
        let parent_hooks_use = if config.hooks_type.is_some() {
            quote! { use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks}; }
        } else if parent_ctx_needed {
            quote! { use ::autumn_web::hooks::{MutationContext, MutationOp}; }
        } else {
            quote! {}
        };
        let parent_ctx_decl = if parent_ctx_needed {
            if parent_ctx_mut {
                quote! { let mut ctx = MutationContext::new(MutationOp::Delete); }
            } else {
                quote! { let ctx = MutationContext::new(MutationOp::Delete); }
            }
        } else {
            quote! {}
        };
        // Assemble the full transactional delete body around a given cascade, split
        // into its read-only `restrict` probe block and its mutating block. Shared
        // by the repository-attribute and model-declared (#1738) forms. The parent's
        // `restrict` dependents are probed before the parent's own `before_delete`
        // hook fires, mirroring the child-tier ordering: a `restrict` 409 must not
        // leave a non-transactional parent hook side effect behind on a doomed
        // transaction (#1800 case 3). The mutating dependents still run after the
        // hook, so a vetoing hook short-circuits them, and before the parent row
        // mutation, so no FK dangles.
        let assemble_cascade_body =
            |cascade_restrict_calls: proc_macro2::TokenStream,
             cascade_mutating_calls: proc_macro2::TokenStream| {
                quote! {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    use ::autumn_web::reexports::diesel_async::AsyncConnection;
                    use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                    #parent_hooks_use

                    #parent_register
                    #tenant_id_setup
                    let mut conn = self.__autumn_acquire_conn().await?;
                    // Deferred OOB delete broadcasts for broadcasts-only cascaded children
                    // (#1369). Accumulated inside the tx and returned on commit, so a
                    // rollback drops them and no spurious client deletes are published.
                    let __autumn_dep_broadcasts: ::std::vec::Vec<(::std::string::String, ::std::string::String)> =
                        ::autumn_web::__private::scoped_immediate_transaction::<
                            ::std::vec::Vec<(::std::string::String, ::std::string::String)>,
                            ::autumn_web::AutumnError, _,
                        >(
                            &mut *conn,
                            |conn| {
                                async move {
                                    let mut __autumn_dep_broadcasts: ::std::vec::Vec<(::std::string::String, ::std::string::String)> =
                                        ::std::vec::Vec::new();
                                    #cc_serialize
                                    #parent_ctx_decl
                                    #parent_idempotency_setup

                                    #parent_load

                                    // #1800 case 3: probe the parent's `restrict`
                                    // dependents (read-only 409) BEFORE the parent
                                    // `before_delete` hook — a blocked delete then never
                                    // leaves a non-transactional parent hook side effect
                                    // behind on a rolled-back transaction. Declares the
                                    // cascade cycle-guard sets, which the mutating block
                                    // below reuses.
                                    #cascade_restrict_calls

                                    #parent_before_delete

                                    // Cascade the mutating dependents (destroy/nullify/
                                    // delete_all) AFTER the hook but BEFORE the parent row
                                    // is removed, so the parent delete never trips a
                                    // foreign-key constraint and no orphan can survive.
                                    #cascade_mutating_calls

                                    // #1325: decrement this row's own
                                    // counter-cached parents before it is
                                    // (soft-)deleted, inside the same cascade
                                    // transaction. A model that is both a
                                    // cascade parent and a counter-cached child
                                    // (reddit-clone's `Comment`) needs both.
                                    #cc_before_delete

                                    #parent_mutation

                                    #parent_vh

                                    #parent_commit_enqueue

                                    Ok(__autumn_dep_broadcasts)
                                }
                                .scope_boxed()
                            },
                        )
                        .await?;
                    ::core::mem::drop(conn);
                    // Publish the cascaded children's OOB delete broadcasts only now that
                    // the transaction has committed (a rolled-back cascade published
                    // nothing). No-op when the buffer is empty / live channels are off.
                    ::autumn_web::repository::publish_deferred_dependent_broadcasts(__autumn_dep_broadcasts);
                    // Always kick the durable commit-hook dispatcher after a dependent
                    // delete: even when this parent has no commit hooks, a cascaded
                    // `dependent = destroy` child may have enqueued one in the same
                    // transaction. The kick is idempotent.
                    ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool);

                    Ok(())
                }
            };

        if config.dependents.is_empty() {
            // ── #1738: model-declared `#[has_many(dependent = ...)]` cascade ──
            //
            // No repository-attribute `dependent(...)` was declared, so consult the
            // model's runtime `Model::dependents()` — an inherent shadow of
            // `AutumnDependents::dependents`, emitted by `#[model]` only when the
            // struct declares dependent associations; otherwise the blanket impl
            // yields an empty slice. When empty this is the prior plain delete body;
            // when non-empty it drives the same transactional cascade as the
            // repository-attribute form, resolving each child repository through the
            // `Pg{Child}Repository` convention baked into the spec's `cascade` thunk.
            let runtime_cascade_restrict = quote! {
                // Codex round-5-B cycle guard: the ACTIVE recursion path, seeded
                // with this parent row so a grandchild that references an ancestor
                // is skipped (cycle) instead of looping, plus a monotonic deleted
                // set. The parent itself is deleted by `#parent_mutation` below, so
                // it stays on the path for the whole cascade (never popped here).
                let mut __autumn_path: ::std::collections::HashSet<(&'static str, i64)> =
                    ::std::collections::HashSet::new();
                let mut __autumn_deleted: ::std::collections::HashSet<(&'static str, i64)> =
                    ::std::collections::HashSet::new();
                // #1800 case 1: physical-delete subset for the diamond revisit-skip.
                let mut __autumn_physically_deleted: ::std::collections::HashSet<(&'static str, i64)> =
                    ::std::collections::HashSet::new();
                __autumn_path.insert((#table_name, id));
                // #1800 case 3 / Phase 1: probe all `restrict` dependents first —
                // a 409 here rolls back before the parent `before_delete` hook (and
                // any mutating action's child hook) fires.
                for __autumn_spec in __autumn_rt_deps.iter().filter(|__s|
                    __s.action == ::autumn_web::repository::DependentAction::Restrict
                ) {
                    __autumn_dep_broadcasts.extend(
                        (__autumn_spec.cascade)(
                            &self.pool,
                            conn,
                            id,
                            #parent_soft_lit,
                            &mut __autumn_path,
                            &mut __autumn_deleted,
                            &mut __autumn_physically_deleted,
                        )
                        .await?
                    );
                }
                // #2427: walk every `destroy` leg read-only, so a deeper
                // `restrict` blocks here too, before any hook fires.
                for __autumn_probe in __autumn_rt_deps.iter().filter_map(|__s| __s.probe) {
                    __autumn_probe(
                        &self.pool,
                        conn,
                        id,
                        #parent_soft_lit,
                        &mut __autumn_path,
                        &mut __autumn_deleted,
                        &mut __autumn_physically_deleted,
                    )
                    .await?;
                }
            };
            let runtime_cascade_mutating = quote! {
                // Phase 2: mutating dependents in declaration order. Reuses the
                // cycle-guard sets declared by the restrict block above.
                for __autumn_spec in __autumn_rt_deps.iter().filter(|__s|
                    __s.action != ::autumn_web::repository::DependentAction::Restrict
                ) {
                    __autumn_dep_broadcasts.extend(
                        (__autumn_spec.cascade)(
                            &self.pool,
                            conn,
                            id,
                            #parent_soft_lit,
                            &mut __autumn_path,
                            &mut __autumn_deleted,
                            &mut __autumn_physically_deleted,
                        )
                        .await?
                    );
                }
            };
            let runtime_body =
                assemble_cascade_body(runtime_cascade_restrict, runtime_cascade_mutating);
            let plain_delete_body = delete_body;
            quote! {
                use ::autumn_web::repository::AutumnDependents as _;
                // Inherent `dependents()` (real specs) shadows the blanket trait
                // method (empty) when the model declares dependents; unqualified
                // call so the shadow wins. Cheap `&[]` for models without any.
                let __autumn_rt_deps = #model_name::dependents();
                if __autumn_rt_deps.is_empty() {
                    #plain_delete_body
                } else {
                    #runtime_body
                }
            }
        } else {
            // ── #1369 repository-attribute `dependent(...)` cascade ──────────
            //
            // Precedence (#1738): a repository declaring `dependent(...)` is the
            // explicit escape hatch, for children whose repository does not follow
            // the `Pg{Child}Repository` convention or lives in another crate. Its
            // compile-time specs are authoritative, and any model-side
            // `#[has_many(dependent = ...)]` is ignored here.
            //
            // Restrict ordering: probe every `restrict` dependent before running any
            // mutating dependent. Mutating actions fire child `before_delete` hooks —
            // counters, cache invalidation, external calls — that are not commit
            // hooks, so a later `restrict` 409 rolls back the DB but cannot retract
            // them. Hoisting the probes ahead of the mutating pass means a blocked
            // delete never touches a child hook.
            let emit_cascade_call_as = |dep: &DependentSpec, action_variant: proc_macro2::Ident| {
                let child_repo = &dep.child_repo;
                let fk = &dep.fk;
                quote! {
                    let __autumn_dep_repo = #child_repo::with_pool_untracked(
                        ::core::clone::Clone::clone(&self.pool)
                    );
                    // Deferred delete broadcasts accumulate here; published only
                    // after the tx commits (see the post-commit region above).
                    __autumn_dep_broadcasts.extend(
                        __autumn_dep_repo
                            .__autumn_apply_dependent_on_conn(
                                conn,
                                #fk,
                                id,
                                ::autumn_web::repository::DependentAction::#action_variant,
                                #parent_soft_lit,
                                &mut __autumn_path,
                                &mut __autumn_deleted,
                                &mut __autumn_physically_deleted,
                            )
                            .await?
                    );
                }
            };
            let emit_cascade_call =
                |dep: &DependentSpec| emit_cascade_call_as(dep, dep.action.variant_ident());
            let restrict_calls: ::std::vec::Vec<_> = config
                .dependents
                .iter()
                .filter(|dep| dep.action == DependentAction::Restrict)
                .map(&emit_cascade_call)
                .collect();
            // #2427: walk every `destroy` leg read-only too, so a `restrict`
            // below it blocks the delete before any hook fires.
            let probe_calls: ::std::vec::Vec<_> = config
                .dependents
                .iter()
                .filter(|dep| dep.action == DependentAction::Destroy)
                .map(|dep| emit_cascade_call_as(dep, format_ident!("Probe")))
                .collect();
            let mutating_calls: ::std::vec::Vec<_> = config
                .dependents
                .iter()
                .filter(|dep| dep.action != DependentAction::Restrict)
                .map(&emit_cascade_call)
                .collect();
            let cascade_restrict_calls = quote! {
                // ── #1788: both-sites override diagnostic ────────────────────
                //
                // The repository-attribute `dependent(...)` above is authoritative
                // and drives this cascade, but the model may also declare
                // `#[has_many(..., dependent = ...)]`. That model-side declaration
                // is then silently overridden and inert, so emit a debug-only warn
                // rather than let a user believe it is active. Mirrors the
                // `across_tenants()` debug-warn template — a
                // `cfg!(debug_assertions)`-gated `tracing::warn!` — so it costs
                // nothing in release. The unqualified `#model_name::dependents()`
                // call resolves to the model's inherent shadow when present and to
                // the blanket `AutumnDependents` fallback otherwise, so the `use` is
                // required for the fallback to resolve. Runs at the top of the
                // restrict (Phase 1) block, before any probe or the parent
                // `before_delete` hook.
                if ::core::cfg!(debug_assertions) {
                    use ::autumn_web::repository::AutumnDependents as _;
                    if !#model_name::dependents().is_empty() {
                        ::autumn_web::reexports::tracing::warn!(
                            "{}: both repository-attribute `dependent(...)` and \
                             model-declared `#[has_many(..., dependent = ...)]` are \
                             present for the same delete; the model-side dependents \
                             are overridden and inert (repository-attribute wins)",
                            ::core::stringify!(#model_name)
                        );
                    }
                }
                // Codex round-5-B cycle guard: the ACTIVE recursion path (seeded
                // with this parent row so a grandchild referencing an ancestor is
                // skipped as a cycle, not looped) plus a monotonic deleted set,
                // both threaded by-ref into every `__autumn_apply_dependent_on_conn`
                // call. The parent is deleted by `#parent_mutation`, so it stays on
                // the path for the whole cascade (not popped here).
                let mut __autumn_path: ::std::collections::HashSet<(&'static str, i64)> =
                    ::std::collections::HashSet::new();
                let mut __autumn_deleted: ::std::collections::HashSet<(&'static str, i64)> =
                    ::std::collections::HashSet::new();
                // #1800 case 1: physical-delete subset for the diamond revisit-skip.
                let mut __autumn_physically_deleted: ::std::collections::HashSet<(&'static str, i64)> =
                    ::std::collections::HashSet::new();
                __autumn_path.insert((#table_name, id));
                // #1800 case 3 / Phase 1: probe all `restrict` dependents first —
                // a 409 here rolls back before the parent `before_delete` hook (and
                // any mutating action's child hook) fires. #2427: then walk every
                // `destroy` leg read-only, so a deeper `restrict` blocks here too.
                #(#restrict_calls)*
                #(#probe_calls)*
            };
            let cascade_mutating_calls = quote! {
                // Phase 2: mutating dependents in declaration order. Reuses the
                // cycle-guard sets declared by the restrict block above.
                #(#mutating_calls)*
            };
            assemble_cascade_body(cascade_restrict_calls, cascade_mutating_calls)
        }
    };

    let (
        save_body,
        update_body,
        delete_body,
        save_many_body,
        save_many_skip_invalid_body,
        update_many_body,
        delete_many_body,
    ) = if config.sharded && config.tenant_scoped {
        let write_guard = &cross_shard_write_guard;
        (
            quote! { #write_guard #validate_insert_new #save_body },
            quote! { #write_guard #update_body },
            quote! { #write_guard #delete_body },
            quote! { #write_guard #validate_insert_each_row #save_many_body },
            quote! { #write_guard #save_many_skip_invalid_body },
            quote! { #write_guard #update_many_body },
            quote! { #write_guard #delete_many_body },
        )
    } else {
        (
            quote! { #validate_insert_new #save_body },
            update_body,
            delete_body,
            quote! { #validate_insert_each_row #save_many_body },
            save_many_skip_invalid_body,
            update_many_body,
            delete_many_body,
        )
    };

    // Compute inline broadcast tokens for broadcasts-only repos (no commit_hooks).
    // These mirror the commit-hook broadcast tokens but use the result value from
    // the wrapped async block (`__autumn_result` / `__autumn_record`) instead of
    // the deserialized commit-hook payload.
    let (
        inline_broadcast_create,
        inline_broadcast_update,
        inline_broadcast_delete,
        inline_update_prefetch,
        inline_delete_prefetch,
        inline_broadcast_update_many,
        inline_delete_many_prefetch,
        inline_broadcast_delete_many,
    ) = if config.broadcasts && !commit_hooks_enabled {
        let base_topic_expr_outer = match generate_topic_format(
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

        // Borrow-only twin of `base_topic_expr_outer` for the `let __topic = ...;`
        // publish sites, where a static topic stays a `&'static str` rather than
        // being re-owned per broadcast. The `String`-typed slots
        // (`__autumn_prev_topic`, the delete tuples, the delete_many pre-fetch
        // vec) keep the owned `topic_expr_outer`.
        let base_topic_ref_outer = match generate_topic_ref(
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

        let scope_topic_to_tenant = |base_topic: TokenStream| {
            if config.tenant_scoped {
                quote! {
                    ::std::format!(
                        "tenant:{}:{}",
                        ::autumn_web::tenancy::DisplayTenantId::tenant_id_str(
                            &__record_ref.tenant_id
                        ),
                        #base_topic
                    )
                }
            } else {
                base_topic
            }
        };
        let topic_expr_outer = scope_topic_to_tenant(base_topic_expr_outer);
        let topic_ref_outer = scope_topic_to_tenant(base_topic_ref_outer);

        let model_prefix_outer = to_snake_case(&config.model_name.to_string());
        let default_container_outer = format!("{}-list", config.table_name);
        let container_expr_outer = config
            .broadcast_container
            .as_deref()
            .unwrap_or(&default_container_outer);

        // As in the commit-hook runner, the create swap id is the container's
        // `&'static str` literal: `publish_oob` only borrows it. (The update
        // path's `(String, OobSwap)` target tuple still owns its copy.)
        let (render_expr_outer, create_swap_id_outer, create_swap_outer, update_id_outer) =
            if let Some(ref render_path) = config.broadcast_render {
                let extract_id = quote! {
                    ::autumn_web::htmx::extract_html_id(
                        &{#render_path(__record_ref)}.into_string()
                    )
                    .unwrap_or_else(|| ::std::format!(
                        "{}-{}",
                        #model_prefix_outer,
                        ::autumn_web::repository::ModelPrimaryKey::primary_key_value(
                            __record_ref
                        )
                    ))
                };
                (
                    quote! { #render_path(__record_ref) },
                    quote! { #container_expr_outer },
                    quote! { ::autumn_web::htmx::OobSwap::BeforeEnd },
                    extract_id,
                )
            } else {
                (
                    quote! {
                        <#model_name as ::autumn_web::live::LiveFragment>::render_fragment(
                            __record_ref
                        )
                    },
                    quote! { #container_expr_outer },
                    quote! {
                        <#model_name as ::autumn_web::live::LiveFragment>::insert_swap()
                    },
                    quote! {
                        <#model_name as ::autumn_web::live::LiveFragment>::dom_id(__record_ref)
                    },
                )
            };

        // Determine whether a pre-fetch is needed before the delete/update body.
        // It is required when:
        //  - the topic is dynamic (it contains a field placeholder such as
        //    "{category}"): after deletion the record is gone and the topic cannot
        //    be interpolated, and an update needs the pre-mutation topic to detect
        //    topic changes and publish a delete on the old channel.
        //  - `broadcast_render` is configured: the custom render fn must run on the
        //    live record to extract the real DOM id for delete broadcasts.
        //
        // The simple case — static topic, no `broadcast_render`, what `--live`
        // scaffolds — keeps the fast, zero-extra-query path.
        let raw_topic_outer = config
            .broadcast_topic
            .as_deref()
            .unwrap_or(&config.table_name);
        let topic_is_dynamic_outer = raw_topic_outer.contains('{');
        // Tenant-scoped repos also need a prefetch on delete: the topic includes the
        // record's tenant_id (`"tenant:{id}:table"`), which is only available from the
        // live row, so we must read it before the DELETE.
        let delete_needs_prefetch =
            topic_is_dynamic_outer || config.broadcast_render.is_some() || config.tenant_scoped;
        // broadcast_render is included: when a custom render fn encodes a mutable field
        // in the element id, the pre-mutation id may differ from the post-mutation id.
        // Capturing __autumn_prev_id lets the update broadcast target the old element
        // even after its id has changed (OobSwap::Target(OuterHTML, "#old-id")).
        let update_needs_prefetch = topic_is_dynamic_outer || config.broadcast_render.is_some();

        // Static fallbacks retained for the non-prefetch path and as the
        // graceful-degradation fallback when the pre-fetch returns None.
        let static_delete_topic_outer: String = {
            if topic_is_dynamic_outer {
                config.table_name.clone()
            } else {
                raw_topic_outer.to_owned()
            }
        };
        // Always fall back to dom_id_for: it uses the user's defined id scheme
        // (e.g. "live-pf-post-{id}" with dashes) rather than the snake_case
        // model_prefix approximation ("live_pf_post-{id}") which would miss its target.
        let inline_delete_id_outer =
            quote! { <#model_name as ::autumn_web::live::LiveFragment>::dom_id_for(id) };

        let ic = quote! {
            if let ::core::result::Result::Ok(ref __autumn_record) = __autumn_result {
                let __record_ref = __autumn_record;
                if let ::core::option::Option::Some(__channels) =
                    ::autumn_web::__private::get_global_channels()
                {
                    let __topic = #topic_ref_outer;
                    let __fragment = #render_expr_outer;
                    let __create_id: &str = #create_swap_id_outer;
                    let __create_swap = #create_swap_outer;
                    if let ::core::result::Result::Err(__err) = __channels
                        .broadcast()
                        .publish_oob(&__topic, __create_id, &__create_swap, &__fragment)
                    {
                        ::autumn_web::reexports::tracing::warn!(
                            error = %__err,
                            "auto-broadcast create failed"
                        );
                    }
                }
            }
        };

        // ── Update broadcast ─────────────────────────────────────────────
        // When the topic is dynamic, a pre-fetch captures the pre-mutation topic
        // (via `inline_update_prefetch` below) so we can detect topic changes and
        // publish a delete on the old channel before inserting on the new one —
        // mirroring the commit-hook `__autumn_previous_topic` logic.
        let inline_update_prefetch = if update_needs_prefetch {
            quote! {
                let (__autumn_prev_topic, __autumn_prev_id):
                    (::core::option::Option<::std::string::String>,
                     ::core::option::Option<::std::string::String>) =
                    match self.find_by_id(id).await {
                        ::core::result::Result::Ok(
                            ::core::option::Option::Some(ref __record_ref),
                        ) => (
                            ::core::option::Option::Some(#topic_expr_outer),
                            ::core::option::Option::Some(#update_id_outer),
                        ),
                        ::core::result::Result::Ok(::core::option::Option::None) => {
                            (::core::option::Option::None, ::core::option::Option::None)
                        }
                        ::core::result::Result::Err(ref __pf_err) => {
                            ::autumn_web::reexports::tracing::warn!(
                                error = %__pf_err,
                                "auto-broadcast update pre-fetch failed; \
                                 topic-change detection skipped"
                            );
                            (::core::option::Option::None, ::core::option::Option::None)
                        }
                    };
            }
        } else {
            quote! {}
        };

        let iu = if update_needs_prefetch {
            quote! {
                if let ::core::result::Result::Ok(ref __autumn_record) = __autumn_result {
                    let __record_ref = __autumn_record;
                    if let ::core::option::Option::Some(__channels) =
                        ::autumn_web::__private::get_global_channels()
                    {
                        let __topic = #topic_ref_outer;
                        let __fragment = #render_expr_outer;
                        let __id = #update_id_outer;

                        let __topic_changed = __autumn_prev_topic
                            .as_deref()
                            .map_or(false, |__prev| __prev != __topic);

                        if __topic_changed {
                            if let ::core::option::Option::Some(ref __prev_topic) =
                                __autumn_prev_topic
                            {
                                let __delete_id =
                                    __autumn_prev_id.as_deref().unwrap_or(&__id);
                                let __delete_fragment = ::autumn_web::html! {};
                                if let ::core::result::Result::Err(__err) = __channels
                                    .broadcast()
                                    .publish_oob(
                                        __prev_topic,
                                        __delete_id,
                                        &::autumn_web::htmx::OobSwap::Delete,
                                        &__delete_fragment,
                                    )
                                {
                                    ::autumn_web::reexports::tracing::warn!(
                                        error = %__err,
                                        "auto-broadcast delete of old topic failed"
                                    );
                                }
                            }
                        }

                        let (__target_id, __swap_strategy): (
                            ::std::string::String,
                            ::autumn_web::htmx::OobSwap,
                        ) = if __topic_changed {
                            (
                                #container_expr_outer.to_string(),
                                <#model_name as ::autumn_web::live::LiveFragment>::insert_swap(),
                            )
                        } else {
                            let __strategy = if let ::core::option::Option::Some(
                                ref __prev_id_val,
                            ) = __autumn_prev_id
                            {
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
                            (__id.clone(), __strategy)
                        };

                        if let ::core::result::Result::Err(__err) = __channels
                            .broadcast()
                            .publish_oob(
                                &__topic,
                                &__target_id,
                                &__swap_strategy,
                                &__fragment,
                            )
                        {
                            ::autumn_web::reexports::tracing::warn!(
                                error = %__err,
                                "auto-broadcast update failed"
                            );
                        }
                    }
                }
            }
        } else {
            quote! {
                if let ::core::result::Result::Ok(ref __autumn_record) = __autumn_result {
                    let __record_ref = __autumn_record;
                    if let ::core::option::Option::Some(__channels) =
                        ::autumn_web::__private::get_global_channels()
                    {
                        let __topic = #topic_ref_outer;
                        let __fragment = #render_expr_outer;
                        let __id = #update_id_outer;
                        if let ::core::result::Result::Err(__err) = __channels
                            .broadcast()
                            .publish_oob(
                                &__topic,
                                &__id,
                                &::autumn_web::htmx::OobSwap::OuterHTML,
                                &__fragment,
                            )
                        {
                            ::autumn_web::reexports::tracing::warn!(
                                error = %__err,
                                "auto-broadcast update failed"
                            );
                        }
                    }
                }
            }
        };

        // ── Delete broadcast ─────────────────────────────────────────────
        // When the topic is dynamic or broadcast_render is set, a pre-fetch loads
        // the record before the DELETE so that the correct topic and DOM id are
        // available even after the row is gone.  The `inline_delete_prefetch` token
        // stream (below) populates `__autumn_prefetched` before the body runs.
        let inline_delete_prefetch = if delete_needs_prefetch {
            quote! {
                let __autumn_prefetched: ::core::option::Option<#model_name> =
                    match self.find_by_id(id).await {
                        ::core::result::Result::Ok(v) => v,
                        ::core::result::Result::Err(ref __pf_err) => {
                            ::autumn_web::reexports::tracing::warn!(
                                error = %__pf_err,
                                "auto-broadcast delete pre-fetch failed; \
                                 static-topic fallback used"
                            );
                            ::core::option::Option::None
                        }
                    };
            }
        } else {
            quote! {}
        };

        let id_ = if delete_needs_prefetch {
            quote! {
                if let ::core::result::Result::Ok(()) = __autumn_result {
                    if let ::core::option::Option::Some(__channels) =
                        ::autumn_web::__private::get_global_channels()
                    {
                        let (__del_topic, __del_id): (
                            ::std::string::String,
                            ::std::string::String,
                        ) = if let ::core::option::Option::Some(ref __record_ref) =
                            __autumn_prefetched
                        {
                            (#topic_expr_outer, #update_id_outer)
                        } else {
                            (
                                #static_delete_topic_outer.to_string(),
                                #inline_delete_id_outer,
                            )
                        };
                        let __fragment = ::autumn_web::html! {};
                        if let ::core::result::Result::Err(__err) = __channels
                            .broadcast()
                            .publish_oob(
                                &__del_topic,
                                &__del_id,
                                &::autumn_web::htmx::OobSwap::Delete,
                                &__fragment,
                            )
                        {
                            ::autumn_web::reexports::tracing::warn!(
                                error = %__err,
                                "auto-broadcast delete failed"
                            );
                        }
                    }
                }
            }
        } else {
            quote! {
                if let ::core::result::Result::Ok(()) = __autumn_result {
                    if let ::core::option::Option::Some(__channels) =
                        ::autumn_web::__private::get_global_channels()
                    {
                        let __del_id = #inline_delete_id_outer;
                        let __fragment = ::autumn_web::html! {};
                        if let ::core::result::Result::Err(__err) = __channels
                            .broadcast()
                            .publish_oob(
                                #static_delete_topic_outer,
                                &__del_id,
                                &::autumn_web::htmx::OobSwap::Delete,
                                &__fragment,
                            )
                        {
                            ::autumn_web::reexports::tracing::warn!(
                                error = %__err,
                                "auto-broadcast delete failed"
                            );
                        }
                    }
                }
            }
        };
        // ── update_many broadcast ─────────────────────────────────────────
        // Broadcast OuterHTML only for the simplest case: static topic and default
        // render. Skipped when `update_needs_prefetch` (dynamic topic or custom
        // render), because a dynamic topic sends OuterHTML to the post-update topic,
        // leaving old-topic subscribers with stale elements and new-topic clients
        // with a failed swap; and a custom render may encode a mutable field in the
        // element id, so a swap keyed by the post-update id misses the element
        // clients hold under the pre-update id. Both need N pre-fetches to handle
        // correctly — use `commit_hooks = true`.
        let ium = if update_needs_prefetch {
            quote! {}
        } else {
            quote! {
                if let ::core::result::Result::Ok(ref __autumn_result_vec) = __autumn_result {
                    if let ::core::option::Option::Some(__channels) =
                        ::autumn_web::__private::get_global_channels()
                    {
                        for __autumn_record in __autumn_result_vec {
                            let __record_ref = __autumn_record;
                            let __topic = #topic_ref_outer;
                            let __fragment = #render_expr_outer;
                            let __id = #update_id_outer;
                            if let ::core::result::Result::Err(__err) = __channels
                                .broadcast()
                                .publish_oob(
                                    &__topic,
                                    &__id,
                                    &::autumn_web::htmx::OobSwap::OuterHTML,
                                    &__fragment,
                                )
                            {
                                ::autumn_web::reexports::tracing::warn!(
                                    error = %__err,
                                    "auto-broadcast update_many failed"
                                );
                            }
                        }
                    }
                }
            }
        }; // end if topic_is_dynamic_outer else branch

        // ── delete_many broadcast ─────────────────────────────────────────
        // When the topic is dynamic or broadcast_render is set, each record is
        // pre-fetched (via find_by_id) before the bulk DELETE so the correct
        // topic and DOM id are available after the rows are gone.
        // NOTE: this is N sequential queries for N ids.  Use commit_hooks = true
        // for better performance on large bulk deletes with dynamic topics.
        let inline_delete_many_prefetch = if delete_needs_prefetch {
            quote! {
                let __autumn_dm_pf: ::std::vec::Vec<(
                    ::std::string::String,
                    ::std::string::String,
                )> = {
                    let mut __pf_results = ::std::vec::Vec::new();
                    if ::autumn_web::__private::get_global_channels().is_some() {
                        for &id in ids {
                            match self.find_by_id(id).await {
                                ::core::result::Result::Ok(
                                    ::core::option::Option::Some(ref __record_ref),
                                ) => {
                                    __pf_results.push((#topic_expr_outer, #update_id_outer));
                                }
                                ::core::result::Result::Ok(
                                    ::core::option::Option::None,
                                ) => {}
                                ::core::result::Result::Err(ref __pf_err) => {
                                    ::autumn_web::reexports::tracing::warn!(
                                        error = %__pf_err,
                                        id,
                                        "auto-broadcast delete_many pre-fetch failed for id; \
                                         static-topic fallback used"
                                    );
                                    __pf_results.push((
                                        #static_delete_topic_outer.to_string(),
                                        <#model_name as ::autumn_web::live::LiveFragment>
                                            ::dom_id_for(id),
                                    ));
                                }
                            }
                        }
                    }
                    __pf_results
                };
            }
        } else {
            quote! {}
        };

        let idm = if delete_needs_prefetch {
            quote! {
                if let ::core::result::Result::Ok(()) = __autumn_result {
                    if let ::core::option::Option::Some(__channels) =
                        ::autumn_web::__private::get_global_channels()
                    {
                        let __fragment = ::autumn_web::html! {};
                        for (__del_topic, __del_id) in &__autumn_dm_pf {
                            if let ::core::result::Result::Err(__err) = __channels
                                .broadcast()
                                .publish_oob(
                                    __del_topic,
                                    __del_id,
                                    &::autumn_web::htmx::OobSwap::Delete,
                                    &__fragment,
                                )
                            {
                                ::autumn_web::reexports::tracing::warn!(
                                    error = %__err,
                                    "auto-broadcast delete_many failed"
                                );
                            }
                        }
                    }
                }
            }
        } else {
            quote! {
                if let ::core::result::Result::Ok(()) = __autumn_result {
                    if let ::core::option::Option::Some(__channels) =
                        ::autumn_web::__private::get_global_channels()
                    {
                        let __fragment = ::autumn_web::html! {};
                        for &id in ids {
                            let __del_id = <#model_name as ::autumn_web::live::LiveFragment>
                                ::dom_id_for(id);
                            if let ::core::result::Result::Err(__err) = __channels
                                .broadcast()
                                .publish_oob(
                                    #static_delete_topic_outer,
                                    &__del_id,
                                    &::autumn_web::htmx::OobSwap::Delete,
                                    &__fragment,
                                )
                            {
                                ::autumn_web::reexports::tracing::warn!(
                                    error = %__err,
                                    "auto-broadcast delete_many failed"
                                );
                            }
                        }
                    }
                }
            }
        };

        (
            ic,
            iu,
            id_,
            inline_update_prefetch,
            inline_delete_prefetch,
            ium,
            inline_delete_many_prefetch,
            idm,
        )
    } else {
        (
            quote! {},
            quote! {},
            quote! {},
            quote! {},
            quote! {},
            quote! {},
            quote! {},
            quote! {},
        )
    };

    // For repos that declare `broadcasts = true` but have no commit_hooks, wire
    // inline broadcasts directly into the save / update / delete method bodies.
    // The commit-hook path already includes the broadcasts in the durable worker;
    // this path fires them synchronously after each mutation instead.
    //
    // When the topic is dynamic or broadcast_render is set, a pre-fetch step runs
    // before the mutation body so that topic interpolation and DOM-id extraction can
    // operate on the live record (delete) or detect topic changes (update).
    let (save_body, update_body, delete_body, update_many_body, delete_many_body) =
        if config.broadcasts && !commit_hooks_enabled {
            (
                quote! {
                    let __autumn_result: ::autumn_web::AutumnResult<#model_name> =
                        async { #save_body }.await;
                    #inline_broadcast_create
                    __autumn_result
                },
                quote! {
                    #inline_update_prefetch
                    let __autumn_result: ::autumn_web::AutumnResult<#model_name> =
                        async { #update_body }.await;
                    #inline_broadcast_update
                    __autumn_result
                },
                quote! {
                    #inline_delete_prefetch
                    let __autumn_result: ::autumn_web::AutumnResult<()> =
                        async { #delete_body }.await;
                    #inline_broadcast_delete
                    __autumn_result
                },
                quote! {
                    let __autumn_result: ::autumn_web::AutumnResult<
                        ::std::vec::Vec<#model_name>,
                    > = async { #update_many_body }.await;
                    #inline_broadcast_update_many
                    __autumn_result
                },
                quote! {
                    #inline_delete_many_prefetch
                    let __autumn_result: ::autumn_web::AutumnResult<()> =
                        async { #delete_many_body }.await;
                    #inline_broadcast_delete_many
                    __autumn_result
                },
            )
        } else {
            (
                save_body,
                update_body,
                delete_body,
                update_many_body,
                delete_many_body,
            )
        };
    Ok(WriteBodies {
        save_body,
        update_body,
        delete_body,
        save_many_body,
        save_many_skip_invalid_body,
        update_many_body,
        delete_many_body,
    })
}
