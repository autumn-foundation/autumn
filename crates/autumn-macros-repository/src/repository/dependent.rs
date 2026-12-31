//! Dependent destroy and nullify cascades (#1369).

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use super::config::{DependentAction, DependentSpec, RepoConfig};
use super::history::vh_insert_ts;
use super::naming::{generate_topic_format, to_snake_case};

pub(super) struct DependentCascade {
    pub(super) dependent_child_helper: TokenStream,
    /// Probe then mutate, for the hook-free body.
    pub(super) delete_many_compiletime_cascade: TokenStream,
    pub(super) delete_many_runtime_cascade: TokenStream,
    /// The read-only probe pass alone, for the hooked body. Runs before the root hooks.
    pub(super) delete_many_compiletime_probe: TokenStream,
    pub(super) delete_many_runtime_probe: TokenStream,
    /// The mutating pass alone, for the hooked body. Runs after the root hooks.
    pub(super) delete_many_compiletime_mutating: TokenStream,
    pub(super) delete_many_runtime_mutating: TokenStream,
    pub(super) delete_many_cascade_tx_bind: TokenStream,
    pub(super) delete_many_cascade_tx_ok: TokenStream,
    pub(super) delete_many_cascade_post_publish: TokenStream,
    pub(super) delete_many_cascade_no_hooks_tail: TokenStream,
}

/// What `emit_dependent_cascade` needs beyond [`RepoConfig`].
// The shared `cc_` prefix is the point: the fields carry the caller's own local
// names, so the moved code needs no renaming (clippy::struct_field_names).
#[allow(clippy::struct_field_names)]
pub(super) struct DependentCascadeInputs<'a> {
    /// The counter-cache spec list this repository maintains.
    pub(super) cc_specs: &'a TokenStream,
    /// The const that says whether that list is non-empty.
    pub(super) cc_has: &'a TokenStream,
    /// Counter-cache: serialize a self-referencing write before any row lock.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache: decrement the parents of a cascaded delete.
    pub(super) cc_before_delete_cascade: &'a TokenStream,
}

/// Emit the `dependent(...)` cascade: the child helper and the delete-many arms.
///
/// `Err` carries the `compile_error!` a bad `dependent(...)` declaration
/// produces, which `repository_macro` returns as its whole expansion, exactly
/// as it did when this code was inline.
// The same grandfathered allows `repository_macro` carries: this body was
// lifted out of it verbatim, so the lint surface moved with the code.
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_dependent_cascade(
    config: &RepoConfig,
    inputs: &DependentCascadeInputs<'_>,
) -> Result<DependentCascade, TokenStream> {
    let DependentCascadeInputs {
        cc_specs,
        cc_has,
        cc_serialize,
        cc_before_delete_cascade,
    } = *inputs;

    let model_name = &config.model_name;
    let table_name = &config.table_name;
    // #2319: a destroy cascade runs on the parent's connection, not through
    // `__autumn_acquire_conn`. Check the guard here too.
    let dependent_unledgered_guard = if config.ledgered {
        quote! {}
    } else {
        quote! {
            ::autumn_web::ledger::refuse_out_of_band_write(
                __table,
                "a repository that is not ledgered",
            )?;
        }
    };
    let table_ident = format_ident!("{table_name}");
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;

    // ── #1369 dependent destroy/nullify ─────────────────────────────
    //
    // Every generated repository exposes an internal, connection-taking helper
    // that applies a `DependentAction` to this model's rows, selected by an
    // arbitrary foreign-key column. It runs on the caller's connection, and so
    // inside the caller's transaction, letting a parent repository's `delete_by_id`
    // cascade to its children transactionally. It is generated for every
    // repository — cheap, and unused when nothing calls it — so the parent side
    // needs only the child repository type, never the child's Diesel schema module.
    let dependent_child_helper = {
        // Per-row DESTROY: mirror the repository delete path for one child id
        // (`__cid`) on the caller's connection — load for-update (soft-delete
        // aware), fire `before_delete`, apply the soft/hard delete mutation,
        // record version history, and enqueue the durable commit hook. This is
        // what makes `dependent = destroy` soft-delete-aware and hook-firing.
        // #2427: a bulk `delete_many` hooks every batch root before it cascades.
        // It then marks the root in `__deleted` under this key. When the cascade
        // reaches that root as another root's descendant, the hook and the
        // commit-hook enqueue already ran, so the leaf must not repeat them.
        let destroy_already_hooked = quote! {
            __deleted.contains(&(::core::concat!(#table_name, "#hooked"), __cid))
        };
        let destroy_before_delete = if config.hooks_type.is_some() {
            quote! {
                if !#destroy_already_hooked {
                    self.hooks.before_delete(&mut ctx, &__record).await?;
                }
            }
        } else {
            quote! {}
        };
        // #1369 AC4: a child declared `broadcasts = true` WITHOUT `commit_hooks`
        // (the scaffolded live path) publishes its OOB delete fragment inline in
        // the normal `delete_by_id` wrapper. The cascade helper bypasses that
        // wrapper, so it must emit the same inline delete broadcast per cascaded
        // child — otherwise live clients keep a stale fragment for a destroyed
        // child. Commit-hook children enqueue the broadcast durably as before
        // (unchanged), so only the broadcasts-only case needs the inline emit.
        let dep_needs_broadcast = config.broadcasts && !commit_hooks_enabled;
        // Version history / commit-hook enqueue / inline broadcast only run when a
        // row was actually mutated; bind the affected-row count only when that
        // gate is needed so hook-free, unversioned, non-broadcasting repos emit no
        // unused binding.
        let dep_needs_post = config.versioned || commit_hooks_enabled || dep_needs_broadcast;
        let destroy_count_bind = if dep_needs_post {
            quote! { let __n }
        } else {
            quote! { let _ }
        };
        // #1369 P1: the child destroy cascade follows the *parent's* delete kind.
        // A child is soft-deleted only when it is a `#[soft_delete]` model AND the
        // parent is being soft-deleted (`__parent_soft`) — leaving the parent row
        // present so the child FK stays valid. When the parent is hard-deleted, a
        // soft-delete child must be hard-deleted too: a soft-deleted child left
        // pointing at a hard-deleted parent is both FK-invalid (NOT NULL FK) and a
        // semantic orphan. Non-soft-delete children are always hard-deleted.
        let destroy_mutation = if config.soft_delete && config.ledgered {
            // #1699: a ledgered child is never hard-deleted, even by a cascade.
            // Erasing the row erases the record the ledger reconstructs, which is
            // what `ledgered` refusing `purge` and requiring `soft_delete` prevents.
            //
            // A soft-deleted parent takes the child with it and records a revision,
            // as any other delete would. A hard-deleted parent leaves no good
            // outcome: erasing the child is refused above, and soft-deleting it
            // leaves a live foreign key pointing at a row about to disappear, which
            // the database rejects, rolling the cascade back with an opaque
            // constraint error. The parent's macro cannot see that this child is
            // ledgered — separate `#[repository]` invocations — so the combination
            // is refused here at runtime, with a typed error naming the fix.
            quote! {
                #destroy_count_bind = {
                    if !__parent_soft {
                        return ::core::result::Result::Err(
                            ::autumn_web::AutumnError::conflict(
                                ::autumn_web::ledger::LedgerError::HardDeleteCascade {
                                    table: #table_name.to_string(),
                                    record_id: __cid,
                                },
                            ),
                        );
                    }
                    let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
                    ::autumn_web::reexports::diesel::update(
                        #table_ident::table.find(__cid).filter(#table_ident::deleted_at.is_null())
                    )
                        .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                        .execute(conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?
                };
            }
        } else if config.soft_delete {
            quote! {
                #destroy_count_bind = if __parent_soft {
                    let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
                    ::autumn_web::reexports::diesel::update(
                        #table_ident::table.find(__cid).filter(#table_ident::deleted_at.is_null())
                    )
                        .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                        .execute(conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?
                } else {
                    ::autumn_web::reexports::diesel::delete(#table_ident::table.find(__cid))
                        .execute(conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?
                };
            }
        } else {
            quote! {
                #destroy_count_bind = ::autumn_web::reexports::diesel::delete(#table_ident::table.find(__cid))
                    .execute(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
            }
        };
        let destroy_vh = if config.versioned {
            vh_insert_ts(
                table_name,
                "delete",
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
        let destroy_commit_enqueue = if commit_hooks_enabled {
            quote! {
                if !#destroy_already_hooked {
                    let __autumn_commit_hook_record = __record.__autumn_commit_hook_to_value()?;
                    ::autumn_web::__private::enqueue_repository_commit_hook_on_conn(
                        conn,
                        Self::__autumn_repository_commit_hook_key(),
                        "delete",
                        ctx.idempotency_key.as_deref(),
                        ::core::option::Option::None,
                        &ctx,
                        &__autumn_commit_hook_record,
                    )
                    .await?;
                }
            }
        } else {
            quote! {}
        };
        let destroy_register = if commit_hooks_enabled {
            quote! { Self::__autumn_register_repository_commit_hooks(); }
        } else {
            quote! {}
        };
        // Live-child filter (`AND deleted_at IS NULL`), gated at runtime on the
        // parent's delete kind (#1369). It applies only when the parent is
        // soft-deleted: the parent row survives and an already soft-deleted child
        // is logically gone, so a live-only selection is correct. For a
        // hard-deleted parent the filter is dropped, so the cascade and the
        // restrict EXISTS probe cover every physically-present child row —
        // otherwise a pre-soft-deleted child whose NOT NULL FK still points at the
        // parent would survive it and make the hard parent DELETE fail, or slip
        // past the existence check as a raw DB 500 instead of a 409. Non-soft-delete
        // children have no `deleted_at` column, so they never get a filter.
        let destroy_live_filter = if config.soft_delete {
            quote! { if __parent_soft { " AND \"deleted_at\" IS NULL" } else { "" } }
        } else {
            quote! { "" }
        };
        // The mutation context (`ctx`) is referenced by the before_delete hook,
        // the version-history writer, and the commit-hook enqueue. Declare it —
        // and import the hooks types — only when at least one of those is
        // present, mirroring the no-hooks delete path so hook-free, unversioned
        // repos emit no unused imports/bindings. `mut` is only required when a
        // hook mutates it (before_delete); version-history reads it immutably.
        let dep_ctx_needed = config.hooks_type.is_some() || dep_needs_post;
        let dep_hooks_use = if config.hooks_type.is_some() {
            quote! { use ::autumn_web::hooks::{MutationContext, MutationOp, MutationHooks}; }
        } else if dep_ctx_needed {
            quote! { use ::autumn_web::hooks::{MutationContext, MutationOp}; }
        } else {
            quote! {}
        };
        let destroy_ctx_decl = if config.hooks_type.is_some() {
            quote! { let mut ctx = MutationContext::new(MutationOp::Delete); }
        } else if dep_ctx_needed {
            quote! { let ctx = MutationContext::new(MutationOp::Delete); }
        } else {
            quote! {}
        };
        // #1369 AC4: inline OOB delete broadcast for a broadcasts-only child,
        // built from the child record already held (`__record`), so no pre-fetch is
        // needed. Mirrors the inline delete broadcast the normal `delete_by_id`
        // wrapper emits — static/dynamic topic, tenant scoping, custom
        // `broadcast_render` — keyed on the destroyed child record.
        //
        // Do not publish a cascaded child's OOB delete mid-transaction: if a later
        // dependent action or the parent mutation fails and the tx rolls back, a
        // mid-tx publish cannot be retracted and clients would drop a fragment for
        // a child that still exists. Accumulate (topic, dom_id) into
        // `__ret_broadcasts` and hand them to the parent, which publishes after
        // commit. Commit-hook children defer via the durable outbox and never
        // accumulate here, so they cannot double-publish.
        let destroy_broadcast = if dep_needs_broadcast {
            let base_topic = match generate_topic_format(
                config
                    .broadcast_topic
                    .as_deref()
                    .unwrap_or(&config.table_name),
                &quote! { __broadcast_rec },
            ) {
                Ok(expr) => expr,
                Err(err) => return Err(err.to_compile_error()),
            };
            let topic_expr = if config.tenant_scoped {
                quote! {
                    ::autumn_web::tenancy::scoped_topic(&__broadcast_rec.tenant_id, #base_topic)
                }
            } else {
                base_topic
            };
            let model_prefix = to_snake_case(&config.model_name.to_string());
            let dom_id_expr = if let Some(ref render_path) = config.broadcast_render {
                quote! {
                    ::autumn_web::htmx::extract_html_id(
                        &{ #render_path(__broadcast_rec) }.into_string()
                    )
                    .unwrap_or_else(|| ::std::format!(
                        "{}-{}",
                        #model_prefix,
                        ::autumn_web::repository::ModelPrimaryKey::primary_key_value(
                            __broadcast_rec
                        )
                    ))
                }
            } else {
                quote! {
                    <#model_name as ::autumn_web::live::LiveFragment>::dom_id(__broadcast_rec)
                }
            };
            quote! {
                {
                    let __broadcast_rec: &#model_name = &__record;
                    // Both expressions already yield an owned `String`;
                    // `ToString::to_string(&..)` around them only copied it
                    // again, per destroyed child row.
                    let __del_topic: ::std::string::String = #topic_expr;
                    let __del_id: ::std::string::String = #dom_id_expr;
                    __ret_broadcasts.push((__del_topic, __del_id));
                }
            }
        } else {
            quote! {}
        };
        // #1739 grandchild recursion: inside the Destroy arm, after selecting a
        // child row but before removing it, recurse into this model's own
        // `dependent(...)` cascade keyed on the child's id, so grandchildren and
        // deeper are destroyed or nullified in the same transaction. Only `destroy`
        // recurses: `delete_all` stays single-level (#1739 scope), and
        // `nullify`/`restrict` remove no rows that could own children. Restrict
        // grandchildren are probed before mutating ones, mirroring the
        // single-record restrict-first ordering; a restrict 409 anywhere in the
        // tree rolls the whole transaction back. `__visited` holds every (table,
        // id) already on the destroy path, and an already-seen row is skipped (see
        // the per-row guard in the loop), so cyclic graphs terminate.
        let has_dependents = !config.dependents.is_empty();
        // Ledger: when this child has none of the per-row machinery the Destroy
        // cascade exists for — no repository-attribute grandchildren, no
        // `before_delete`/etc. hooks, no version history/commit-hook/broadcast
        // bookkeeping, and it is never soft-deleted — the per-row reload-then-
        // delete loop below does no work a single batched statement couldn't:
        // `#destroy_mutation`'s plain-hard-delete arm never reads `__record`, and
        // nothing else in Phase 2 needs it either. Route that case through the
        // same `dependent_delete_all` runtime helper already used for the
        // `DeleteAll` action (which already batches its optional counter-cache
        // decrement via `counter_cache_before_delete_many`), guarded by an
        // additional RUNTIME check that this model has no *model-attribute*
        // `#[has_many(dependent = ...)]` grandchildren either — `has_dependents`
        // only rules out the repository-attribute route, and the two routes are
        // resolved independently (see `dep_autumn_dependents_use` below). A model
        // with runtime grandchildren still needs the per-row loop to cascade into
        // them, so it falls through to the unchanged path at runtime.
        // Codex review, PR #2647: `position(...)` is excluded too. A bulk
        // multi-row DELETE removes several same-scope siblings in one
        // statement, but the row-level compaction triggers `position(...)`
        // installs only ever see one departing row at a time (see
        // `delete_chunk_size`'s `config.position.is_some()` guard in
        // `hooked_bulk.rs`, which forces single-row chunks for the exact same
        // reason) — removing several ranked siblings at once leaves the
        // survivors' ranks gapped or duplicated instead of compacted.
        let destroy_leaf = !has_dependents
            && config.hooks_type.is_none()
            && !dep_needs_post
            && !config.ledgered
            && config.position.is_none();
        let destroy_fast_path_eligible = destroy_leaf && !config.soft_delete;
        // The same leaf with `soft_delete`. `dependent_delete_all` does not fit it:
        // the rows and the statement follow the parent's delete kind, and a later
        // path of the same cascade must know which rows this one took.
        let destroy_soft_fast_path_eligible = destroy_leaf && config.soft_delete;
        // The grandchildren follow this child's delete kind: a soft-delete child
        // is only soft-deleted when its parent is (`__parent_soft`), so its own
        // children inherit `__parent_soft`; a non-soft-delete child is always hard
        // deleted, so its children cascade as a hard delete (`false`).
        let child_soft_for_grandchildren = if config.soft_delete {
            quote! { __parent_soft }
        } else {
            quote! { false }
        };
        let emit_grandchild_call = |dep: &DependentSpec| {
            let child_repo = &dep.child_repo;
            let fk = &dep.fk;
            let action_variant = dep.action.variant_ident();
            quote! {
                {
                    let __autumn_gc_repo = #child_repo::with_pool_untracked(
                        ::core::clone::Clone::clone(&self.pool)
                    );
                    // The helper already returns a boxed `dyn Future` (see its
                    // definition), so the recursive edge is type-erased and this
                    // call needs no further boxing. The connection and visited set
                    // are reborrowed; the future is awaited immediately so it never
                    // outlives `__autumn_gc_repo`.
                    __ret_broadcasts.extend(
                        __autumn_gc_repo.__autumn_apply_dependent_on_conn(
                            conn,
                            #fk,
                            __cid,
                            ::autumn_web::repository::DependentAction::#action_variant,
                            #child_soft_for_grandchildren,
                            __path,
                            __deleted,
                            __physical,
                        ).await?
                    );
                }
            }
        };
        // #2427: the read-only twin of `emit_grandchild_call`, for `destroy`
        // legs. It walks the leg with `Probe`, so a `restrict` at any depth is
        // found before the first hook fires.
        let grandchild_probe_calls: ::std::vec::Vec<_> = config
            .dependents
            .iter()
            .filter(|dep| dep.action == DependentAction::Destroy)
            .map(|dep| {
                let child_repo = &dep.child_repo;
                let fk = &dep.fk;
                quote! {
                    {
                        let __autumn_gc_repo = #child_repo::with_pool_untracked(
                            ::core::clone::Clone::clone(&self.pool)
                        );
                        __autumn_gc_repo.__autumn_apply_dependent_on_conn(
                            conn,
                            #fk,
                            __cid,
                            ::autumn_web::repository::DependentAction::Probe,
                            #child_soft_for_grandchildren,
                            __path,
                            __deleted,
                            __physical,
                        ).await?;
                    }
                }
            })
            .collect();
        let grandchild_restrict_calls: ::std::vec::Vec<_> = config
            .dependents
            .iter()
            .filter(|dep| dep.action == DependentAction::Restrict)
            .map(&emit_grandchild_call)
            .collect();
        let grandchild_mutating_calls: ::std::vec::Vec<_> = config
            .dependents
            .iter()
            .filter(|dep| dep.action != DependentAction::Restrict)
            .map(&emit_grandchild_call)
            .collect();
        // #1739 (repo-attribute deps): compile-time recursion over
        // `config.dependents`. Emitted ONLY when this repo declares
        // `dependent(...)`. Codex round-5-A: the restrict PROBE and the mutating
        // cascade are split into two token blocks so the caller can run the
        // read-only restrict probe BEFORE the child's `before_delete` hook and
        // the mutating (destroy/nullify) grandchildren AFTER it — see the Destroy
        // arm below.
        let compiletime_grandchild_restrict = quote! {
            #(#grandchild_restrict_calls)*
        };
        let compiletime_grandchild_mutating = quote! {
            #(#grandchild_mutating_calls)*
        };
        // Codex P1 (model-side deps): when this repo declares no
        // repository-attribute `dependent(...)`, its grandchildren may be declared
        // only on the child model, via `#[has_many(..., dependent = ...)]`. That
        // populates the runtime `Model::dependents()` slice but leaves
        // `config.dependents` empty, so the compile-time recursion above is empty
        // and the child row would be deleted while its own children still
        // FK-reference it — an FK failure on a hard delete, or silent orphans.
        // Consult this model's runtime specs instead and recurse into each
        // grandchild, mirroring the top-level model-side dispatch: restrict-probe
        // first, where a 409 rolls the whole tx back, then mutating. It reuses the
        // `__visited` cycle guard, the boxed-future `fn` recursion that keeps the
        // `Send` edge erased, and the `__ret_broadcasts` buffer. For a model with
        // no dependents it iterates an empty `&[]`.
        //
        // #1800 case 2: the restrict and mutating blocks are emitted in separate
        // loops — the restrict probe pre-scans every selected child id before any
        // child hook — so each re-binds `__autumn_gc_rt_deps` independently rather
        // than sharing one binding.
        let runtime_grandchild_restrict = quote! {
            // Inherent `dependents()` (real specs) shadows the blanket trait
            // method (empty); unqualified so the shadow wins, `&[]` otherwise.
            let __autumn_gc_rt_deps = #model_name::dependents();
            for __autumn_gc_spec in __autumn_gc_rt_deps.iter().filter(|__s|
                __s.action == ::autumn_web::repository::DependentAction::Restrict
            ) {
                __ret_broadcasts.extend(
                    (__autumn_gc_spec.cascade)(
                        &self.pool,
                        conn,
                        __cid,
                        #child_soft_for_grandchildren,
                        __path,
                        __deleted,
                        __physical,
                    ).await?
                );
            }
        };
        let compiletime_grandchild_probe = quote! {
            #(#grandchild_probe_calls)*
        };
        let runtime_grandchild_probe = quote! {
            let __autumn_gc_rt_deps = #model_name::dependents();
            for __autumn_gc_probe in __autumn_gc_rt_deps.iter().filter_map(|__s| __s.probe) {
                __autumn_gc_probe(
                    &self.pool,
                    conn,
                    __cid,
                    #child_soft_for_grandchildren,
                    __path,
                    __deleted,
                    __physical,
                ).await?;
            }
        };
        let runtime_grandchild_mutating = quote! {
            let __autumn_gc_rt_deps = #model_name::dependents();
            for __autumn_gc_spec in __autumn_gc_rt_deps.iter().filter(|__s|
                __s.action != ::autumn_web::repository::DependentAction::Restrict
            ) {
                __ret_broadcasts.extend(
                    (__autumn_gc_spec.cascade)(
                        &self.pool,
                        conn,
                        __cid,
                        #child_soft_for_grandchildren,
                        __path,
                        __deleted,
                        __physical,
                    ).await?
                );
            }
        };
        // Precedence (mirrors the top-level rule exactly to avoid double-cascade):
        // repository-attribute `config.dependents` WINS when present. So with
        // repo-attribute deps we emit the #1739 compile-time recursion ONLY; with
        // none we walk the runtime `Model::dependents()` ONLY. A grandchild is
        // therefore never processed by both paths. Codex round-5-A: the restrict
        // probe and mutating cascade are chosen as a matching pair so the Destroy
        // arm can bracket the child `before_delete` hook between them.
        let grandchild_restrict_cascade = if has_dependents {
            compiletime_grandchild_restrict
        } else {
            runtime_grandchild_restrict
        };
        let grandchild_probe_cascade = if has_dependents {
            compiletime_grandchild_probe
        } else {
            runtime_grandchild_probe
        };
        let grandchild_mutating_cascade = if has_dependents {
            compiletime_grandchild_mutating
        } else {
            runtime_grandchild_mutating
        };
        // `use AutumnDependents` brings the blanket `dependents()` fallback into
        // scope for the runtime walk (models without dependents), matching the
        // top-level dispatch. Emitted only where the runtime walk is.
        let dep_autumn_dependents_use = if has_dependents {
            quote! {}
        } else {
            quote! { use ::autumn_web::repository::AutumnDependents as _; }
        };

        // Declaration and return of the deferred-broadcast buffer for the Destroy
        // arm. A broadcasts-only child accumulates its own OOB delete fragments,
        // and when this repo has dependents (#1739) grandchild cascades return
        // their broadcasts here to propagate up to the top-level parent for
        // post-commit publishing. A repo with neither returns an empty buffer.
        // The arm always declares `__ret_broadcasts` (hence `true`): with
        // repo-attribute deps for the #1739 compile-time grandchild broadcasts,
        // and without them for the model-side runtime walk, which always emits its
        // `__ret_broadcasts.extend(...)` even when the loop is a no-op.
        // `dep_needs_broadcast` still drives this repo's own accumulation.
        let needs_ret_buffer = true;
        let destroy_ret_decl = if needs_ret_buffer {
            quote! {
                let mut __ret_broadcasts: ::std::vec::Vec<(::std::string::String, ::std::string::String)> =
                    ::std::vec::Vec::new();
            }
        } else {
            quote! {}
        };
        let destroy_ret_value = if needs_ret_buffer {
            quote! { __ret_broadcasts }
        } else {
            quote! { ::std::vec::Vec::new() }
        };
        let destroy_post_mutation = if dep_needs_post {
            quote! {
                if __n != 0 {
                    #destroy_vh
                    #destroy_commit_enqueue
                    #destroy_broadcast
                }
            }
        } else {
            quote! {}
        };
        // #1800 case 1: record every handled row — soft or physical — in the
        // monotonic `__deleted` set, so the bulk `delete_many` root dedup and hook
        // double-fire guard skips a root already processed as another root's
        // descendant. A soft-deleted descendant must land here, or its
        // `before_delete` fires again in the bulk root loop.
        //
        // Record only physically-removed rows in `__physical`. A soft delete leaves
        // the row present, so the diamond revisit-skip — which consults `__physical`,
        // not `__deleted` — must not see it; otherwise a later hard-delete path,
        // reached through a hard-deleted sibling or parent in a mixed diamond, would
        // skip it and leave a dangling FK or fail the hard delete. A non-soft child,
        // or a soft child under a hard parent, is always physically deleted and
        // lands in both sets.
        let destroy_deleted_mark = if config.soft_delete {
            quote! {
                __deleted.insert((#table_name, __cid));
                if !__parent_soft {
                    __physical.insert((#table_name, __cid));
                }
            }
        } else {
            quote! {
                __deleted.insert((#table_name, __cid));
                __physical.insert((#table_name, __cid));
            }
        };
        // #1800 case 1, companion guard. A soft-deleted row is deliberately absent
        // from `__physical` and present only in `__deleted`, so the Phase-2
        // revisit-skip — which consults `__physical` so the diamond's hard branch
        // can still reach the row — does not suppress a later soft re-visit of the
        // same row in a pure-soft diamond, which would re-fire `before_delete` and
        // re-issue a no-op UPDATE. Skip it here instead: if this visit would
        // soft-delete (`__parent_soft`) and the row is already soft-deleted, it is
        // logically gone. A hard re-visit still proceeds to physically delete it.
        let destroy_soft_revisit_skip = if config.soft_delete {
            quote! {
                if __parent_soft && __record.deleted_at.is_some() {
                    __path.remove(&(#table_name, __cid));
                    continue;
                }
            }
        } else {
            quote! {}
        };

        // Ledger: the unmodified per-row Destroy body — one bulk `FOR UPDATE` id
        // select, a restrict pre-scan pass, then a reload-then-mutate pass per
        // child id. Emitted verbatim regardless of `destroy_fast_path_eligible` so
        // a model with runtime (`#[has_many(dependent = ...)]`) grandchildren —
        // invisible to `has_dependents`, which only sees the repository-attribute
        // route — still gets the recursive cascade it needs; see
        // `destroy_fast_path` below.
        // The locked child-id selection, shared by the Probe arm and the Destroy
        // loop. Both must take the same `FOR UPDATE` lock before any restrict
        // probe, so no FK insert slips in between probe and delete.
        let destroy_select_ids = quote! {
            #[derive(::autumn_web::reexports::diesel::QueryableByName)]
            struct __AutumnDepId {
                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                id: i64,
            }
            // Codex P2, "lock children before the restrict pre-scan": this id
            // selection takes `FOR UPDATE` on every selected child row before the
            // read-only restrict pre-scan below. Under READ COMMITTED an FK insert
            // of a `restrict` grandchild takes `FOR KEY SHARE` on the referenced
            // child row, so holding `FOR UPDATE` here blocks that insert until this
            // transaction ends. A concurrent grandchild therefore cannot slip in
            // between the pre-scan `EXISTS` probe and either the Phase-2 reload /
            // `before_delete` hook or the child delete. The Phase-2 reload still
            // calls `.for_update()`, but that is now a no-op re-lock rather than
            // the first lock. The lock is hoisted from Phase 2 to here, over the
            // same rows in the same parent→child order, so it adds no new deadlock
            // class, and `ORDER BY id` makes acquisition order deterministic
            // across concurrent cascades. This covers `delete_by_id` and both
            // `delete_many` bulk paths, and both soft and hard child deletes:
            // `#destroy_live_filter` is applied before `FOR UPDATE`, so the locked
            // rows match the rows the later passes operate on.
            //
            // The `FOR UPDATE` clause is emitted only on Postgres. SQLite rejects
            // `SELECT … FOR UPDATE` and needs no such clause: its single-writer
            // database-level lock already serializes concurrent cascades — the
            // rationale that also degrades the DSL `maybe_for_update!` seam to a
            // plain read. `backend_select!` picks the suffix in autumn-web's own
            // compilation, so the Postgres SQL is byte-identical to before and the
            // SQLite form drops the clause.
            let __for_update: &str = ::autumn_web::backend_select! {
                pg => { " FOR UPDATE" },
                sqlite => { "" },
            };
            let __q = format!(
                "SELECT id FROM \"{}\" WHERE \"{}\" = $1{} ORDER BY id{}",
                __table, __fk_column, #destroy_live_filter, __for_update
            );
            let __ids: ::std::vec::Vec<__AutumnDepId> =
                ::autumn_web::reexports::diesel::sql_query(__q)
                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(__parent_id)
                    .load::<__AutumnDepId>(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
        };

        // The two passes over the selected ids. The caller runs `#cc_serialize`
        // and `#destroy_select_ids` first.
        let destroy_per_row_passes = quote! {
            // #1800 case 2, pre-scan pass: probe the `restrict` grandchildren of
            // every selected child id before any child `before_delete` hook fires.
            // Codex round-5-A already ordered a child's own grandchild restrict
            // ahead of that child's hook, but the probe sat inside the per-child
            // mutating loop, so with several siblings an earlier sibling's
            // `before_delete` fired and only then did a later sibling's restrict
            // grandchild return the 409. The transaction rolls back; a
            // non-transactional hook side effect does not. Hoisting the read-only
            // probe into its own pass closes that window. The probe mutates
            // neither `__path` nor `__deleted` — a `restrict` action is a pure
            // `SELECT EXISTS` — so it is safe ahead of, and need not re-run in, the
            // mutating pass.
            for __row in &__ids {
                let __cid = __row.id;
                // #1800, "re-probe restricts on hard revisits": skip a row already
                // physically removed elsewhere, whose restrict grandchildren were
                // probed on that path. This consults `__physical`, not the
                // all-handled `__deleted`, to match the Phase-2 diamond
                // revisit-skip below: a row merely soft-deleted on an earlier path
                // is in `__deleted` but not in `__physical`, so a later
                // hard-delete revisit still re-runs this pre-scan. Keyed on
                // `__deleted` it would skip the probe while Phase 2, keyed on
                // `__physical`, still hard-deletes the row — firing the child hook
                // and falling through to a raw FK failure instead of the typed 409
                // when the row has a soft-deleted restrict dependent. The
                // hard-path probe drops the live filter, since `__parent_soft` is
                // false there, so it includes the soft-deleted dependent and
                // returns the 409 before any hook. The probe body may be empty, so
                // this is a positive guard rather than an early `continue`, which
                // clippy flags as redundant when it is the loop's last statement.
                if !__physical.contains(&(#table_name, __cid)) {
                    #grandchild_restrict_cascade
                }
            }
            // Phase 2: now that every sibling's restrict grandchildren have
            // passed, fire hooks and mutate.
            for __row in __ids {
                let __cid = __row.id;
                // The diamond traversal revisit-skip (Codex round-5-B, #1800 case
                // 1). Skip a row already physically removed, which dedups across
                // independent batch roots and branches. It consults `__physical`,
                // not the all-handled `__deleted`: a row soft-deleted on an
                // earlier path is not physically gone, so a later hard path in a
                // mixed diamond must still remove it. A redundant soft re-visit is
                // caught by the `__record.deleted_at` guard below once reloaded,
                // so a soft-handled row is not re-hooked either.
                if __physical.contains(&(#table_name, __cid)) {
                    continue;
                }
                // #1739 cycle guard (now the ACTIVE-path stack): skip a (table,
                // id) already on the current destroy path. `insert` returns false
                // when the row is already present, so a self- or mutual-reference
                // (e.g. a grandchild pointing back at an ancestor) is not
                // re-entered and the traversal terminates. Pushed here before
                // descending; popped after this row's subtree completes (see the
                // `__path.remove` below), so a completed sibling/root never
                // suppresses a later cascade.
                if !__path.insert((#table_name, __cid)) {
                    continue;
                }
                // #1369: reload the exact id the parent-soft-gated selection
                // returned. Do not re-apply `#sd_filter` (`deleted_at IS NULL`)
                // here: on a hard parent delete the selection deliberately
                // includes already soft-deleted children, whose FK still
                // references the parent, so a live-only reload would return
                // `None`, skip the hard delete, and leave the row to FK-fail the
                // parent DELETE. The id set is authoritative for the parent kind,
                // and the row is locked with `for_update`.
                let __record = ::autumn_web::maybe_for_update!(#table_ident::table.find(__cid).select(#model_name::as_select()))
                    .first::<#model_name>(conn)
                    .await
                    .optional()
                    .map_err(::autumn_web::AutumnError::from)?;
                if let ::core::option::Option::Some(__record) = __record {
                    // #1800 case 1: skip a redundant SOFT re-visit of an already-
                    // soft-deleted row (it is not in `__deleted`).
                    #destroy_soft_revisit_skip
                    #destroy_ctx_decl
                    // #1800 case 2: this child's own `restrict` grandchildren were
                    // already probed in the pre-scan pass above (read-only 409),
                    // so the child `before_delete` hook only ever fires once every
                    // reachable sibling restrict has passed.
                    #destroy_before_delete
                    // #1739: mutate this child's OWN dependents (grandchildren)
                    // before removing the child row, so a hard delete never
                    // leaves an FK-dangling grandchild and never FK-fails the
                    // child delete.
                    #grandchild_mutating_cascade
                    // #1325: this child's OWN counter caches move as it is
                    // destroyed, in the cascade's transaction. Without it a
                    // `dependent = destroy` parent silently leaves every
                    // surviving grandparent's count inflated.
                    #cc_before_delete_cascade
                    #destroy_mutation
                    // #1800 case 1: record the row as gone ONLY when it was
                    // physically deleted (a soft-deleted row stays reachable for a
                    // later hard-delete path).
                    #destroy_deleted_mark
                    #destroy_post_mutation
                }
                // Codex round-5-B: pop this row off the ACTIVE path once its
                // whole subtree is processed, so it only ever blocks re-entry
                // WHILE on the recursion stack (cycle-break), never afterwards.
                // Runs whether or not the row was still present.
                __path.remove(&(#table_name, __cid));
            }
            ::core::result::Result::Ok(#destroy_ret_value)
        };
        let destroy_per_row_loop = quote! {
            #cc_serialize
            #destroy_select_ids
            #destroy_per_row_passes
        };

        // The probe walk proper: lock the child ids, then probe each child's
        // `restrict` legs and recurse into its `destroy` legs.
        //
        // The counter-cache advisory lock comes first, as in the Destroy loop, so
        // both passes lock in the same order. A row reached by two paths is probed
        // once: the walk records it in `__deleted` under a `#probed` key (one per
        // parent delete kind), or a layered diamond would cost 2^depth reads.
        let probe_walk = quote! {
            #destroy_ret_decl
            #cc_serialize
            #destroy_select_ids
            let __probed_table: &'static str = if __parent_soft {
                ::core::concat!(#table_name, "#probed-soft")
            } else {
                ::core::concat!(#table_name, "#probed")
            };
            for __row in &__ids {
                let __cid = __row.id;
                if __physical.contains(&(#table_name, __cid))
                    || __deleted.contains(&(__probed_table, __cid))
                {
                    continue;
                }
                if !__path.insert((#table_name, __cid)) {
                    continue;
                }
                #grandchild_restrict_cascade
                #grandchild_probe_cascade
                __path.remove(&(#table_name, __cid));
                __deleted.insert((__probed_table, __cid));
            }
            ::core::result::Result::Ok(#destroy_ret_value)
        };
        // A leg with no `restrict` and no `destroy` below it has nothing to probe.
        // Skip the child-id select (and its row locks) for it: the walk would read
        // every child row just to run an empty loop.
        let probe_arm = if has_dependents {
            let has_probeable_leg = config.dependents.iter().any(|dep| {
                matches!(
                    dep.action,
                    DependentAction::Restrict | DependentAction::Destroy
                )
            });
            if has_probeable_leg {
                probe_walk
            } else {
                quote! { ::core::result::Result::Ok(::std::vec::Vec::new()) }
            }
        } else {
            quote! {
                if #model_name::dependents().iter().any(|__s| {
                    __s.action == ::autumn_web::repository::DependentAction::Restrict
                        || __s.probe.is_some()
                }) {
                    #probe_walk
                } else {
                    ::core::result::Result::Ok(::std::vec::Vec::new())
                }
            }
        };

        // Ledger: when `destroy_fast_path_eligible` (no repository-attribute
        // grandchildren, no hooks, no version-history/commit-hook/broadcast
        // bookkeeping, never soft-deleted, no `position(...)` — see where it's
        // computed above), route through the SAME bulk helper the `DeleteAll`
        // action already uses
        // (`dependent_delete_all`, which already batches its optional
        // counter-cache decrement via `counter_cache_before_delete_many` instead
        // of one decrement per row) rather than the per-row reload-then-delete
        // loop, which for this exact configuration reloads a record nothing reads
        // (`#destroy_mutation`'s plain-hard-delete arm deletes by id alone) and
        // deletes it one row at a time. `has_dependents` only rules out
        // repository-attribute grandchildren; a model can still declare runtime
        // grandchildren via `#[has_many(dependent = ...)]`, invisible to this
        // macro invocation, so this checks `#model_name::dependents()` — cheap,
        // no DB round trip — and falls back to the untouched per-row loop when it
        // is non-empty.
        let destroy_body = if destroy_fast_path_eligible {
            quote! {
                if #model_name::dependents().is_empty() {
                    ::autumn_web::repository::dependent_delete_all(
                        conn,
                        __table,
                        #cc_specs,
                        #cc_has,
                        __fk_column,
                        __parent_id,
                    )
                    .await?;
                    ::core::result::Result::Ok(#destroy_ret_value)
                } else {
                    #destroy_per_row_loop
                }
            }
        } else if destroy_soft_fast_path_eligible {
            // Same ids, same locks, same guards as the per-row passes, with one
            // write for each chunk instead of a reload and a write for each row.
            // The ids are locked, so no row can change between the two statements.
            // The chunk size is that of `delete_many`.
            quote! {
                #cc_serialize
                #destroy_select_ids
                if #model_name::dependents().is_empty() {
                    let __ids: ::std::vec::Vec<i64> = __ids
                        .into_iter()
                        .map(|__row| __row.id)
                        .filter(|__cid| {
                            !__physical.contains(&(#table_name, *__cid))
                                && !__path.contains(&(#table_name, *__cid))
                        })
                        .collect();
                    let __now = ::autumn_web::db::SqlDateTime::from(::autumn_web::time::ambient_civil_utc());
                    for __chunk in __ids.chunks(1000) {
                        ::autumn_web::repository::counter_cache_before_delete_many(
                            conn, #cc_specs, __chunk,
                        ).await?;
                        let __rows = #table_ident::table.filter(#table_ident::id.eq_any(__chunk));
                        if __parent_soft {
                            ::autumn_web::reexports::diesel::update(
                                __rows.filter(#table_ident::deleted_at.is_null())
                            )
                                .set(#table_ident::deleted_at.eq(::core::option::Option::Some(__now)))
                                .execute(conn)
                                .await
                        } else {
                            ::autumn_web::reexports::diesel::delete(__rows).execute(conn).await
                        }
                        .map_err(::autumn_web::AutumnError::from)?;
                    }
                    for __cid in __ids {
                        #destroy_deleted_mark
                    }
                    ::core::result::Result::Ok(#destroy_ret_value)
                } else {
                    #destroy_per_row_passes
                }
            }
        } else {
            destroy_per_row_loop
        };

        quote! {
            /// Apply a [`DependentAction`](::autumn_web::repository::DependentAction)
            /// to this model's rows whose `__fk_column` equals `__parent_id`,
            /// on the caller's connection/transaction. Framework plumbing for
            /// `#[repository(..., dependent(...))]` (#1369); not a public API.
            ///
            /// `__parent_soft` is the parent repository's delete kind: `true`
            /// when the parent is being soft-deleted, `false` when hard-deleted.
            /// The `Destroy` action follows it so a soft-delete child is only
            /// soft-deleted alongside a soft-deleted parent (see below).
            ///
            /// Returns the `(topic, dom_id)` OOB delete broadcasts accumulated for
            /// `broadcasts = true` (non-commit-hook) children — the parent
            /// publishes them only AFTER its transaction commits, so a rolled-back
            /// cascade broadcasts nothing. Grandchild cascades (#1739) propagate
            /// their broadcasts up through this same buffer. Empty for a repo with
            /// no dependents and no broadcasting children.
            ///
            /// #1739: the `Destroy` cascade is recursive — for each destroyed
            /// child it invokes the child's OWN `dependent(...)` cascade against
            /// the same connection, so grandchildren (and deeper) are handled in
            /// one transaction. `__visited` carries the (table, id) rows already on
            /// the destroy path; an already-seen row is skipped, so self- and
            /// mutual-referential graphs terminate. `delete_all` remains
            /// single-level by design (#1739 scope).
            // #1739: returns an explicitly boxed `dyn Future` rather than being an
            // `async fn`. The Destroy cascade is recursive and, for a self- or
            // mutual-referential `dependent(...)` graph, calls back into an
            // `__autumn_apply_dependent_on_conn` of this same type. An `async fn`'s
            // anonymous future cannot then be proven `Send` — the auto-trait check
            // is circular — so the cascade, and every `delete_by_id` driving it,
            // would fail its `+ Send` bound. A `Pin<Box<dyn Future + Send>>` erases
            // the recursive edge behind a trait object whose `Send` is axiomatic.
            #[doc(hidden)]
            // Codex round-5-B split the single cycle set into an active-path stack
            // plus a monotonic handled set; #1800 case 1 added the physical-delete
            // subset, taking this framework-internal helper to 9 parameters; the
            // extra guards are intentional (see the doc above).
            #[allow(clippy::too_many_arguments)]
            pub fn __autumn_apply_dependent_on_conn<'__dep>(
                &'__dep self,
                conn: &'__dep mut ::autumn_web::RuntimeConnection,
                __fk_column: &'__dep str,
                __parent_id: i64,
                __action: ::autumn_web::repository::DependentAction,
                __parent_soft: bool,
                // Three guard sets are threaded through the recursion (Codex
                // round-5-B, #1800 case 1).
                //
                // `__path` is the active recursion stack: a (table, id) is pushed
                // before descending into its children and popped once its subtree
                // completes. It breaks self- and mutual-referential cycles only.
                //
                // `__deleted` is a monotonic set of every row the cascade handled,
                // soft or physical. The bulk `delete_many` root dedup and hook
                // double-fire guard consults it, so a root already processed as
                // another root's descendant is neither re-cascaded nor re-hooked —
                // which is why a soft-handled row must be recorded here (#1800).
                //
                // `__physical` is the subset physically removed; the diamond
                // revisit-skip consults only it, so a hard-delete path can still
                // remove a row a soft-delete path merely marked `deleted_at` on.
                // Keeping `__path` separate lets a batch process a descendant root
                // before its ancestor without the ancestor's cascade pre-skipping a
                // still-referenced intermediate.
                __path: &'__dep mut ::std::collections::HashSet<(&'static str, i64)>,
                __deleted: &'__dep mut ::std::collections::HashSet<(&'static str, i64)>,
                __physical: &'__dep mut ::std::collections::HashSet<(&'static str, i64)>,
            ) -> ::std::pin::Pin<::std::boxed::Box<
                dyn ::std::future::Future<
                    Output = ::autumn_web::AutumnResult<
                        ::std::vec::Vec<(::std::string::String, ::std::string::String)>,
                    >,
                > + ::core::marker::Send + '__dep,
            >> {
                ::std::boxed::Box::pin(async move {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                #dep_hooks_use
                #dep_autumn_dependents_use
                let __table: &str = #table_name;
                match __action {
                    // Restrict, Nullify, and DeleteAll are pure dynamic SQL over
                    // `__table` and `__fk_column`, both runtime `&str`s here, and
                    // nothing in them is checked against this model's `schema.rs`.
                    // They live in `autumn_web::repository` so the statements and
                    // their `QueryableByName` rows compile once per program rather
                    // than once per repository. Only `Destroy` stays generated: it
                    // loads and deletes through diesel's typed DSL and recurses
                    // through this repository's own pool.
                    ::autumn_web::repository::DependentAction::Restrict => {
                        ::autumn_web::repository::dependent_restrict(
                            conn,
                            __table,
                            stringify!(#model_name),
                            #destroy_live_filter,
                            __fk_column,
                            __parent_id,
                        )
                        .await?;
                        ::core::result::Result::Ok(::std::vec::Vec::new())
                    }
                    ::autumn_web::repository::DependentAction::Nullify => {
                        ::autumn_web::repository::dependent_nullify(
                            conn,
                            __table,
                            #cc_specs,
                            #cc_has,
                            __fk_column,
                            __parent_id,
                        )
                        .await?;
                        ::core::result::Result::Ok(::std::vec::Vec::new())
                    }
                    ::autumn_web::repository::DependentAction::DeleteAll => {
                        ::autumn_web::repository::dependent_delete_all(
                            conn,
                            __table,
                            #cc_specs,
                            #cc_has,
                            __fk_column,
                            __parent_id,
                        )
                        .await?;
                        ::core::result::Result::Ok(::std::vec::Vec::new())
                    }
                    // #2427: read-only walk of a `destroy` leg. The parent runs it
                    // before any hook, so a `restrict` at any depth returns the 409
                    // before the first hook fires. It writes nothing; it only
                    // pushes and pops `__path` to stop cycles.
                    ::autumn_web::repository::DependentAction::Probe => {
                        #probe_arm
                    }
                    ::autumn_web::repository::DependentAction::Destroy => {
                        #dependent_unledgered_guard
                        // Recursive cascade (#1739): each child row's mutation is
                        // applied inline, and BEFORE that mutation this repo's own
                        // `dependent(...)` cascade is invoked against the child id,
                        // so grandchildren (and deeper) are destroyed/nullified
                        // within the same transaction. A `__visited` (table, id)
                        // set breaks self-/mutual-referential cycles.
                        #destroy_register
                        #destroy_ret_decl
                        #destroy_body
                    }
                }
                })
            }
        }
    };

    // #1740 + Codex P1: bulk `delete_many` dependent cascade. `delete_many` once
    // bypassed `dependent(...)` entirely — a plain bulk parent delete — silently
    // orphaning children. These tokens splice the same cascade the single-record
    // delete path runs into both `delete_many_body` codegen branches, hooks and
    // no-hooks. A repository-attribute `dependent(...)` drives it at compile time;
    // a model-declared `#[has_many(dependent = ...)]` drives it at run time via
    // `Model::dependents()`. A model with no dependents keeps its exact prior bulk
    // codegen. Correctness over raw throughput: children cascade per parent row
    // through the shared `__autumn_apply_dependent_on_conn` helper, so `destroy`
    // recurses into grandchildren for free (#1739).
    //
    // The parent's delete kind drives the child `destroy` cascade: soft when the
    // parent repo is `#[soft_delete]`, hard otherwise.
    let delete_many_parent_soft_lit = if config.soft_delete {
        quote! { true }
    } else {
        quote! { false }
    };
    let emit_delete_many_cascade_call_as =
        |dep: &DependentSpec, action_variant: proc_macro2::Ident| {
            let child_repo = &dep.child_repo;
            let fk = &dep.fk;
            quote! {
                let __autumn_dep_repo = #child_repo::with_pool_untracked(
                    ::core::clone::Clone::clone(&self.pool)
                );
                __autumn_dep_broadcasts.extend(
                    __autumn_dep_repo
                        .__autumn_apply_dependent_on_conn(
                            conn,
                            #fk,
                            __autumn_pid,
                            ::autumn_web::repository::DependentAction::#action_variant,
                            #delete_many_parent_soft_lit,
                            &mut __autumn_path,
                            &mut __autumn_deleted,
                            &mut __autumn_physically_deleted,
                        )
                        .await?
                );
            }
        };
    let emit_delete_many_cascade_call =
        |dep: &DependentSpec| emit_delete_many_cascade_call_as(dep, dep.action.variant_ident());
    let delete_many_probe_calls: ::std::vec::Vec<_> = config
        .dependents
        .iter()
        .filter(|dep| dep.action == DependentAction::Destroy)
        .map(|dep| emit_delete_many_cascade_call_as(dep, format_ident!("Probe")))
        .collect();
    let delete_many_restrict_calls: ::std::vec::Vec<_> = config
        .dependents
        .iter()
        .filter(|dep| dep.action == DependentAction::Restrict)
        .map(&emit_delete_many_cascade_call)
        .collect();
    let delete_many_mutating_calls: ::std::vec::Vec<_> = config
        .dependents
        .iter()
        .filter(|dep| dep.action != DependentAction::Restrict)
        .map(&emit_delete_many_cascade_call)
        .collect();
    // The affected parents are (re)loaded, tenant- and live-filtered and
    // row-locked, exactly as the single-record path locks its parent, so the
    // cascade runs only for rows this call actually deletes (never for a
    // wrong-tenant or already-soft-deleted id present in the input slice).
    let delete_many_live_filter = if config.soft_delete {
        quote! { .filter(#table_ident::deleted_at.is_null()) }
    } else {
        quote! {}
    };
    let delete_many_preload_chunk = if config.tenant_scoped {
        quote! {
            let __autumn_dep_q = #table_ident::table
                .filter(#table_ident::id.eq_any(chunk))
                #delete_many_live_filter;
            let __autumn_dep_rows: ::std::vec::Vec<#model_name> =
                if let ::core::option::Option::Some(t) = tenant_id {
                    ::autumn_web::maybe_for_update!(__autumn_dep_q.filter(#table_ident::tenant_id.eq(t)).select(#model_name::as_select()))
                        .load::<#model_name>(conn).await
                } else {
                    ::autumn_web::maybe_for_update!(__autumn_dep_q.select(#model_name::as_select())).load::<#model_name>(conn).await
                }
                .map_err(::autumn_web::AutumnError::from)?;
        }
    } else {
        quote! {
            let __autumn_dep_rows: ::std::vec::Vec<#model_name> =
                ::autumn_web::maybe_for_update!(#table_ident::table
                    .filter(#table_ident::id.eq_any(chunk))
                    #delete_many_live_filter.select(#model_name::as_select()))

                    .load::<#model_name>(conn).await
                    .map_err(::autumn_web::AutumnError::from)?;
        }
    };
    // Shared preamble: preload the affected parents — tenant- and live-filtered,
    // row-locked — collect their ids, and declare the two cascade-guard sets plus
    // the deferred-broadcast buffer. Used by both the compile-time
    // (repo-attribute) and runtime (model-declared) cascade blocks.
    //
    // The bulk cascade threads two guard sets, not one monotonic visited set.
    // `__autumn_path` is the active recursion stack, pushed before a node's own
    // cascade and popped right after, and breaks cycles only. `__autumn_deleted`
    // is the monotonic set of rows actually removed. A monotonic pre-seed marked a
    // batch root visited before it was deleted, so a self-referential `dependent =
    // destroy` batch that processed a descendant root before its ancestor made the
    // ancestor's cascade skip that descendant while deleting the intermediate it
    // still references, tripping an immediate foreign-key constraint. With the
    // split, a descendant root's Phase-2 iteration pushes and pops itself on
    // `__autumn_path`, so it is neither on the path nor yet in `__autumn_deleted`
    // when the ancestor's cascade reaches it: the ancestor cascades it
    // deepest-first, and once truly removed `__autumn_deleted` skips it everywhere
    // after — no double delete, no double hook, including in the bulk-root hook
    // loop. Cycles still terminate via `__autumn_path`.
    let delete_many_collect_parents = quote! {
        let mut __autumn_path: ::std::collections::HashSet<(&'static str, i64)> =
            ::std::collections::HashSet::new();
        let mut __autumn_deleted: ::std::collections::HashSet<(&'static str, i64)> =
            ::std::collections::HashSet::new();
        // #1800 case 1: the physical-delete subset, consulted only by the diamond
        // revisit-skip inside the leaf executor (not by the bulk root dedup, which
        // uses the "all handled" `__autumn_deleted`).
        let mut __autumn_physically_deleted: ::std::collections::HashSet<(&'static str, i64)> =
            ::std::collections::HashSet::new();
        let mut __autumn_dep_broadcasts: ::std::vec::Vec<(::std::string::String, ::std::string::String)> =
            ::std::vec::Vec::new();
        let mut __autumn_dep_parent_ids: ::std::vec::Vec<i64> = ::std::vec::Vec::new();
        for chunk in ids.chunks(1000) {
            #delete_many_preload_chunk
            __autumn_dep_parent_ids.extend(__autumn_dep_rows.iter().map(|__r| __r.id));
        }
    };
    // Compile-time (repository-attribute `dependent(...)`) bulk cascade, spliced
    // inside the transaction BEFORE the bulk parent delete. Restrict probes for
    // every parent run first (a 409 rolls the whole transaction back before any
    // mutating action), then the mutating dependents.
    let delete_many_compiletime_probe = quote! {
        #delete_many_collect_parents
        // Phase 1: probe all `restrict` dependents for every parent first, then
        // walk every `destroy` leg read-only (#2427). A 409 here fires no hook.
        for &__autumn_pid in &__autumn_dep_parent_ids {
            #(#delete_many_restrict_calls)*
            __autumn_path.insert((#table_name, __autumn_pid));
            #(#delete_many_probe_calls)*
            __autumn_path.remove(&(#table_name, __autumn_pid));
        }
    };
    let delete_many_compiletime_mutating = quote! {
        // Phase 2: mutating dependents per parent, in declaration order.
        for &__autumn_pid in &__autumn_dep_parent_ids {
            // Codex round-5-B: a root already cascade-deleted as ANOTHER root's
            // descendant is genuinely gone — skip it (its whole subtree was already
            // handled deepest-first by that ancestor). Do NOT monotonically pre-seed
            // it; instead push it onto the ACTIVE path only for the span of its own
            // cascade (cycle-break for a self-referential child pointing back at it),
            // then pop. A later ancestor can then still cascade this root deepest-first
            // instead of pre-skipping a still-referenced intermediate (immediate-FK).
            if __autumn_deleted.contains(&(#table_name, __autumn_pid)) {
                continue;
            }
            __autumn_path.insert((#table_name, __autumn_pid));
            #(#delete_many_mutating_calls)*
            __autumn_path.remove(&(#table_name, __autumn_pid));
        }
    };
    let delete_many_compiletime_cascade = quote! {
        #delete_many_compiletime_probe
        #delete_many_compiletime_mutating
    };
    // Runtime (model-declared `#[has_many(dependent = ...)]`) bulk cascade
    // (Codex P1). When the repository declares NO `dependent(...)`, `delete_many`
    // must mirror the single-record `delete_by_id` runtime dispatch: walk the
    // model's `Model::dependents()` specs per parent — restrict-probe first, then
    // mutating — reusing the SAME leaf executor / boxed-future recursion /
    // deferred-broadcast buffer as the compile-time path. Requires `__autumn_rt_deps`
    // (the `Model::dependents()` slice) to be bound in the enclosing scope.
    let delete_many_runtime_probe = quote! {
        #delete_many_collect_parents
        // Phase 1: probe every parent's `restrict` dependents first, then walk
        // every `destroy` leg read-only (#2427). A 409 here fires no hook.
        for &__autumn_pid in &__autumn_dep_parent_ids {
            for __autumn_spec in __autumn_rt_deps.iter().filter(|__s|
                __s.action == ::autumn_web::repository::DependentAction::Restrict
            ) {
                __autumn_dep_broadcasts.extend(
                    (__autumn_spec.cascade)(
                        &self.pool,
                        conn,
                        __autumn_pid,
                        #delete_many_parent_soft_lit,
                        &mut __autumn_path,
                        &mut __autumn_deleted,
                        &mut __autumn_physically_deleted,
                    )
                    .await?
                );
            }
            __autumn_path.insert((#table_name, __autumn_pid));
            for __autumn_probe in __autumn_rt_deps.iter().filter_map(|__s| __s.probe) {
                __autumn_probe(
                    &self.pool,
                    conn,
                    __autumn_pid,
                    #delete_many_parent_soft_lit,
                    &mut __autumn_path,
                    &mut __autumn_deleted,
                    &mut __autumn_physically_deleted,
                )
                .await?;
            }
            __autumn_path.remove(&(#table_name, __autumn_pid));
        }
    };
    let delete_many_runtime_mutating = quote! {
        // Phase 2: mutating dependents per parent, in declaration order.
        for &__autumn_pid in &__autumn_dep_parent_ids {
            // Codex round-5-B (mirrors the compile-time block): skip a root already
            // cascade-deleted as another root's descendant; otherwise bracket its own
            // cascade with an ACTIVE-path push/pop (cycle-break only), NOT a monotonic
            // pre-seed — so a later ancestor can still cascade it deepest-first without
            // pre-skipping a still-referenced intermediate (immediate-FK).
            if __autumn_deleted.contains(&(#table_name, __autumn_pid)) {
                continue;
            }
            __autumn_path.insert((#table_name, __autumn_pid));
            for __autumn_spec in __autumn_rt_deps.iter().filter(|__s|
                __s.action != ::autumn_web::repository::DependentAction::Restrict
            ) {
                __autumn_dep_broadcasts.extend(
                    (__autumn_spec.cascade)(
                        &self.pool,
                        conn,
                        __autumn_pid,
                        #delete_many_parent_soft_lit,
                        &mut __autumn_path,
                        &mut __autumn_deleted,
                        &mut __autumn_physically_deleted,
                    )
                    .await?
                );
            }
            __autumn_path.remove(&(#table_name, __autumn_pid));
        }
    };
    let delete_many_runtime_cascade = quote! {
        #delete_many_runtime_probe
        #delete_many_runtime_mutating
    };
    // When a cascade runs, the transaction returns the deferred child broadcasts
    // so they can be published post-commit (a rolled-back cascade publishes
    // nothing). These "cascade" variants of the tx bind / return / publish / tail
    // tokens are shared by the compile-time and runtime cascade forms; the "plain"
    // (no-cascade) forms return `()` exactly as before (byte-identical bulk
    // codegen for a model with no dependents at all).
    let delete_many_cascade_tx_bind = quote! { let __autumn_dep_broadcasts = };
    let delete_many_cascade_tx_ok = quote! { Ok(__autumn_dep_broadcasts) };
    let delete_many_cascade_post_publish = quote! {
        ::autumn_web::repository::publish_deferred_dependent_broadcasts(__autumn_dep_broadcasts);
        // A cascaded `destroy` child may have enqueued a commit hook in the
        // same transaction; kick the durable dispatcher (idempotent).
        ::autumn_web::__private::kick_repository_commit_hook_dispatcher(&self.pool);
    };
    // The no-hooks `delete_many` body ends with the transaction as its tail
    // expression (`... .await`). With a cascade it must instead await-and-bind,
    // then publish the deferred broadcasts after commit; the plain form keeps the
    // exact prior `.await` tail (returning the transaction's Result).
    let delete_many_cascade_no_hooks_tail = quote! {
        ?;
        ::core::mem::drop(conn);
        #delete_many_cascade_post_publish
        Ok(())
    };
    Ok(DependentCascade {
        dependent_child_helper,
        delete_many_compiletime_cascade,
        delete_many_runtime_cascade,
        delete_many_compiletime_probe,
        delete_many_runtime_probe,
        delete_many_compiletime_mutating,
        delete_many_runtime_mutating,
        delete_many_cascade_tx_bind,
        delete_many_cascade_tx_ok,
        delete_many_cascade_post_publish,
        delete_many_cascade_no_hooks_tail,
    })
}
