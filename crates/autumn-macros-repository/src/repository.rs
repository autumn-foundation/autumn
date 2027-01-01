//! `#[repository(Model)]` proc macro implementation.
//!
//! Generates a concrete `PgXxxRepository` struct with:
//! - Auto-generated CRUD (`find_by_id`, `find_all`, save, update, `delete_by_id`, count, `exists_by_id`)
//! - Derived queries parsed from trait method names (`find_by_field`, `count_by_field`, etc.)
//! - `FromRequestParts` extractor impl
//!
//! Uses native async fn in traits (Rust 1.75+) - no `async_trait` crate needed.
//! Uses `diesel-async` `RunQueryDsl` for async queries - no sync `interact()`.

// Every item here is crate-internal by design: this crate exports nothing but
// its proc-macro entry points, so `pub(crate)` can never widen to anything
// callers see. It is kept over `pub` to say so (clippy::redundant_pub_crate).
#![allow(clippy::redundant_pub_crate)]

mod coherence;
mod commit_points;
mod config;
mod crud;
mod dependent;
mod derived;
mod derived_queries;
mod history;
mod hooked;
mod hooked_bulk;
mod naming;
mod parse;
mod plain;
mod plain_bulk;
#[cfg(feature = "position")]
mod position;
mod query_surface;
mod read_surface;
mod scoped_query;
#[cfg(test)]
mod tests;
mod write_bodies;

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{ItemTrait, TraitItem};

#[cfg(feature = "api")]
pub(crate) use self::config::McpExpose;
#[cfg(any(feature = "api", feature = "retention"))]
pub(crate) use self::config::RepoConfig;
#[cfg(feature = "api")]
pub(crate) use self::naming::to_snake_case;

use self::coherence::{generate_coherence_items, parse_method_coherence_attrs, write_method_names};
use self::commit_points::invalidate_after_each_write;
use self::crud::{CrudBodies, CrudBodiesInputs, emit_crud_bodies};
use self::dependent::{DependentCascade, DependentCascadeInputs, emit_dependent_cascade};
use self::derived::ledgered_derived_delete_error;
use self::derived_queries::{DerivedQueries, DerivedQueriesInputs, emit_derived_queries};
use self::history::{
    history_flush_method_ts, maybe_validate_insert, parse_version_history_sensitive,
};
use self::parse::parse_repo_args;
#[cfg(feature = "position")]
use self::position::position_impl_methods;
use self::query_surface::{QuerySurface, QuerySurfaceInputs, emit_query_surface};
use self::read_surface::{ReadSurface, ReadSurfaceInputs, emit_read_surface};
use self::scoped_query::{ScopedQueryItems, emit_scoped_query};
use self::write_bodies::{WriteBodies, WriteBodyInputs, emit_write_bodies};

fn timeout_route_init(read_route_init: &TokenStream) -> TokenStream {
    quote! {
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
                // Zero disables the timeout. Keep positive sub-ms limits enabled.
                <u64 as ::std::convert::TryFrom<u128>>::try_from(d.as_millis())
                    .unwrap_or(__AUTUMN_PG_TIMEOUT_MAX_MS)
                    .clamp(u64::from(!d.is_zero()), __AUTUMN_PG_TIMEOUT_MAX_MS)
            });
        let __autumn_slow_threshold = state.slow_query_threshold();
        let __autumn_route: ::std::option::Option<::std::string::String> = _parts
            .extensions
            .get::<::autumn_web::reexports::axum::extract::MatchedPath>()
            .map(|p| p.as_str().to_owned());
        #read_route_init
    }
}

#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames
)]
#[allow(clippy::cognitive_complexity)]
pub fn repository_macro(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut config = match parse_repo_args(attr) {
        Ok(c) => c,
        Err(err) => return err.to_compile_error(),
    };

    let trait_def: ItemTrait = match syn::parse2(item) {
        Ok(t) => t,
        Err(err) => return err.to_compile_error(),
    };

    // #2319: a derived `delete_by_*` is one bulk write with no revision.
    if config.ledgered
        && let Some(err) = ledgered_derived_delete_error(&trait_def)
    {
        return err.to_compile_error();
    }

    if config.broadcasts && config.hooks_type.is_none() {
        config.hooks_type = Some(format_ident!("Pg{}InternalHooks", trait_def.ident));
        config.generated_internal_hooks = true;
    }

    // #3056: a declared edge binds invalidation to the commit. An attribute
    // that does not parse is reported by `generate_coherence_items`.
    config.declared_invalidation_edges = !config.invalidates.is_empty()
        || parse_method_coherence_attrs(&trait_def)
            .is_ok_and(|overrides| overrides.values().any(|o| !o.invalidates.is_empty()));

    let model_name = &config.model_name;
    let table_name = &config.table_name;
    let table_ident = format_ident!("{table_name}");
    let trait_name = &trait_def.ident;
    let pg_name = format_ident!("Pg{trait_name}");
    let sqlite_name = format_ident!("Sqlite{trait_name}");
    let history_flush_method = history_flush_method_ts(&config);
    let new_name = format_ident!("New{model_name}");
    let update_name = format_ident!("Update{model_name}");
    let vis = &trait_def.vis;
    let commit_hooks_enabled = config.hooks_type.is_some() && config.commit_hooks;
    // Issue #1358: `move_to`/`move_before`/`move_after`/`move_up`/`move_down`.
    // Empty when `position(...)` is not declared.
    #[cfg(not(feature = "position"))]
    let position_impl_methods_ts = TokenStream::new();
    #[cfg(feature = "position")]
    let position_impl_methods_ts = position_impl_methods(&config, &table_ident);
    // The ordering column a `position(...)` repository assigns and reorders is
    // a framework-maintained column, so it is registered as a claim (#1769): a
    // `#[derivation]` on another model naming the same `(table, column)` would
    // adjust it arithmetically and replace it on backfill, breaking the
    // ordered-list invariant, and the boot refuses the pair.
    let position_claim_registration = config.position.as_ref().map_or_else(
        || quote! {},
        |spec| {
            let column = spec.column.as_str();
            let table = table_ident.to_string();
            let model_name = &config.model_name;
            quote! {
                ::autumn_web::reexports::inventory::submit! {
                    ::autumn_web::derivation::CounterCacheClaim {
                        model: ::core::stringify!(#model_name),
                        child_table: #table,
                        parent_table: #table,
                        column: #column,
                        direct_sql: true,
                        module_path: ::core::module_path!(),
                    }
                }
            }
        },
    );

    // ── #1325 counter caches ────────────────────────────────────────────────
    //
    // `#[model]` and `#[repository]` are separate proc-macro invocations, so this
    // macro cannot see the model's `#[belongs_to(..., counter_cache)]` attributes.
    // The bridge is the one `Model::dependents()` uses: the model emits inherent
    // `counter_caches()` / `HAS_COUNTER_CACHES` items that shadow an empty blanket
    // impl, and the generated code names them by concrete path. Each fragment
    // below is emitted into every mutation path unconditionally. For a model with
    // no counter cache the slice is empty, so the loop body never runs and no
    // statement is issued, and the flag is a `const false` the optimizer folds
    // away.
    //
    // Both fragments carry their own `use` of the trait inside a block expression,
    // so a model relying on the blanket impl resolves without this macro injecting
    // an import into every arm's scope.
    let cc_specs = quote! {
        {
            #[allow(unused_imports)]
            use ::autumn_web::repository::AutumnCounterCaches as _;
            <#model_name>::counter_caches()
        }
    };
    let cc_has = quote! {
        ({
            #[allow(unused_imports)]
            use ::autumn_web::repository::AutumnCounterCaches as _;
            <#model_name>::HAS_COUNTER_CACHES
        })
    };
    // Increment every counter-cached parent of the freshly inserted `record`.
    // Placed inside the mutation's transaction, after the insert.
    let cc_after_insert = quote! {
        ::autumn_web::repository::counter_cache_after_insert(conn, #cc_specs, &record).await?;
    };
    // Decrement before the row is (soft-)deleted: the parent is resolved from
    // the still-present child row, and for a soft-deleting model the sub-select
    // requires it to still be live, so a repeated delete moves nothing.
    let cc_before_delete = quote! {
        ::autumn_web::repository::counter_cache_before_delete_by_id(conn, #cc_specs, id).await?;
    };
    // Snapshot the foreign keys before an update so the post-update record can
    // be diffed against them. Issues no statement when there are no specs.
    let cc_capture = quote! {
        let __autumn_cc_before =
            ::autumn_web::repository::counter_cache_capture_fks(conn, #cc_specs, id).await?;
    };
    // Bulk variants. `save_many`/`save_many_skip_invalid` fold a chunk into one
    // `+ n` per parent; `delete_many` decrements every affected parent in a
    // single statement; `update_many` captures the whole batch's foreign keys in
    // one `SELECT` per leg and diffs each returned record against them.
    let cc_after_insert_chunk = quote! {
        ::autumn_web::repository::counter_cache_after_insert_many(
            conn, #cc_specs, &chunk_inserted,
        ).await?;
    };
    let cc_capture_many = quote! {
        let __autumn_cc_before_many =
            ::autumn_web::repository::counter_cache_capture_fks_many(conn, #cc_specs, ids).await?;
    };
    // Every counter-cache hook takes the per-table advisory lock that
    // serializes mutations on a table with a leg onto itself, but a hook runs
    // where the mutation needs it, and several mutations row-lock before that
    // point: `upsert_many` loads each chunk `FOR UPDATE` before it can diff it,
    // the hooked delete loads the row `FOR UPDATE` for `before_delete`,
    // `delete_many` preloads its rows, the dependent cascade locks the child
    // ids, and a retention sweep locks its batch. Two such transactions that
    // each hold the other's parent row would deadlock on the way to the
    // advisory lock, so each of those paths takes it first, at the top of its
    // transaction; the hook's later take is then a re-entrant no-op. A model
    // without a self-referential leg issues nothing here.
    let cc_serialize = quote! {
        ::autumn_web::repository::counter_cache_serialize_self_referential(
            conn, #cc_specs,
        ).await?;
    };
    let cc_after_upsert_chunk = quote! {
        ::autumn_web::repository::counter_cache_after_upsert_many(
            conn, #cc_specs, &existing_rows, &chunk_upserted,
        ).await?;
    };
    let cc_after_update_chunk = quote! {
        ::autumn_web::repository::counter_cache_after_update_many(
            conn, #cc_specs, &__autumn_cc_before_many, &chunk_updated,
        ).await?;
    };

    // Move the counters for any leg whose foreign key actually changed.
    let cc_after_update = quote! {
        ::autumn_web::repository::counter_cache_after_update(
            conn, #cc_specs, &__autumn_cc_before, &record,
        ).await?;
    };
    // Increment before a soft-deleted row is revived, while the sub-select can
    // still see it as soft-deleted — restoring a live row is then a no-op.
    let cc_before_restore = quote! {
        ::autumn_web::repository::counter_cache_before_restore_by_id(conn, #cc_specs, id).await?;
    };

    // Several no-hooks mutation paths are deliberately transaction-free: they
    // issue exactly one statement, so a `BEGIN`/`COMMIT` round trip would be pure
    // overhead. A counter cache makes that one statement two, which must commit or
    // roll back together. Those paths therefore need a transaction if and only if
    // the model declares a counter cache — which this macro cannot see, and learns
    // from the model's `const HAS_COUNTER_CACHES`.
    //
    // That used to be spelled as an early-return transactional variant followed by
    // the original statement: the whole mutation body twice, at seven sites per
    // repository. Free at runtime, since the const folds, but not at compile time —
    // both copies are parsed, name-resolved, type-checked, and borrow-checked on
    // every build, together about 13.5% of every generated repository.
    // `maybe_immediate_transaction` takes the const as a runtime flag and opens a
    // transaction only when it is set, so the body is emitted once and runtime
    // behaviour is unchanged.
    //
    // `body` is spliced inside `|conn| async move { … }`, so it must end in
    // `Ok(<value>)` and may use `conn` freely. The result is a complete tail
    // expression: call sites splice it instead of their bare statement, not before it.

    // Cascade variants (#1325). `__autumn_apply_dependent_on_conn` removes or
    // detaches THIS model's rows on behalf of a parent's `dependent(...)`
    // cascade; those rows may themselves be counter-cached children of some
    // other parent, whose counters have to move too — otherwise a
    // `dependent = destroy` on `User` silently leaves every surviving post's
    // `comment_count` inflated.
    let cc_before_delete_cascade = quote! {
        ::autumn_web::repository::counter_cache_before_delete_by_id(
            conn, #cc_specs, __cid,
        ).await?;
    };

    // Soft-delete filter fragment: appended to every finder when soft_delete is true.    // Soft-delete filter fragment: appended to every finder when soft_delete is true.
    let sd_filter = if config.soft_delete {
        quote! { .filter(#table_ident::deleted_at.is_null()) }
    } else {
        quote! {}
    };

    // The decrement has to see exactly the rows the delete will remove. On a
    // tenant-scoped repository the delete carries a `tenant_id` filter the raw
    // `chunk` does not, so an id belonging to another tenant would decrement a
    // counter for a child that survives — and the transaction commits, so
    // nothing rolls it back. Narrow the chunk to the deletable rows first.
    let cc_delete_chunk_scope = if config.tenant_scoped {
        quote! {
            let __autumn_cc_scoped: ::std::vec::Vec<i64> = {
                let __q = #table_ident::table
                    .filter(#table_ident::id.eq_any(chunk))
                    #sd_filter;
                if let ::core::option::Option::Some(ref t) = tenant_id {
                    __q.filter(#table_ident::tenant_id.eq(t))
                        .select(#table_ident::id)
                        .load::<i64>(conn)
                        .await
                } else {
                    __q.select(#table_ident::id).load::<i64>(conn).await
                }
                .map_err(::autumn_web::AutumnError::from)?
            };
            let __autumn_cc_chunk: &[i64] = &__autumn_cc_scoped;
        }
    } else {
        quote! {
            let __autumn_cc_chunk: &[i64] = chunk;
        }
    };
    let cc_before_delete_chunk = quote! {
        if #cc_has {
            #cc_delete_chunk_scope
            ::autumn_web::repository::counter_cache_before_delete_many(
                conn, #cc_specs, __autumn_cc_chunk,
            ).await?;
        }
    };

    // #1841 owner-scoping: when the repository declares `owner = <column>`, we
    // emit owner-filtered `list_scoped` / `search_page_scoped` methods so the
    // generated `#[secured]` index/search never returns other users' rows. The
    // column ident is bound here once; `owner_column.is_some()` gates every scoped
    // emission below so an ordinary `#[repository]` (no `owner =`) is unaffected.
    let owner_col_ident = config.owner_column.as_ref().map(|c| format_ident!("{c}"));

    let cascade = match emit_dependent_cascade(
        &config,
        &DependentCascadeInputs {
            cc_specs: &cc_specs,
            cc_has: &cc_has,
            cc_serialize: &cc_serialize,
            cc_before_delete_cascade: &cc_before_delete_cascade,
        },
    ) {
        Ok(cascade) => cascade,
        Err(compile_err) => return compile_err,
    };
    let DependentCascade {
        dependent_child_helper,
        ..
    } = &cascade;

    let DerivedQueries {
        derived_trait_methods,
        derived_impl_methods,
        find_or_create_specs,
        grouped_aggregate_specs,
        derived_one_shard_helpers,
    } = emit_derived_queries(
        &config,
        &DerivedQueriesInputs {
            trait_def: &trait_def,
        },
    );

    // ── Build struct fields, extractor init, and CRUD bodies ──────────────
    //
    // With `hooks_type` present, the struct gains a `hooks` field, the extractor
    // initialises it with `Default::default()`, and the save, update, and delete
    // methods are wrapped in a transactional hook lifecycle (before_* → persist).
    // Without it, the generated code is identical to the pre-hooks version.

    let tenant_struct_field = if config.tenant_scoped {
        quote! { across_tenants: bool, }
    } else {
        quote! {}
    };

    let tenant_clone_field = if config.tenant_scoped {
        quote! { across_tenants: self.across_tenants, }
    } else {
        quote! {}
    };

    let tenant_init_field = if config.tenant_scoped {
        quote! { across_tenants: false, }
    } else {
        quote! {}
    };

    // `__autumn_shards` carries the full ShardSet for cross-shard fan-out
    // under `across_tenants()`. Only present when `sharded = true`; `None`
    // in constructors that lack request context (from_shard, with_pool_untracked).
    let shards_struct_field = if config.sharded {
        quote! {
            #[doc(hidden)]
            __autumn_shards: ::core::option::Option<::autumn_web::sharding::ShardSet>,
            // Pins a fleet database open while this repository lives, so a
            // lazily acquired connection never finds its pool closed
            // (ADR 0019). `None` for configured shards.
            #[doc(hidden)]
            __autumn_shard_lease: ::core::option::Option<::autumn_web::sharding::ShardLease>,
        }
    } else {
        quote! {}
    };

    let shards_clone_field = if config.sharded {
        quote! {
            __autumn_shards: self.__autumn_shards.clone(),
            __autumn_shard_lease: self.__autumn_shard_lease.clone(),
        }
    } else {
        quote! {}
    };

    // The non-sharded extractor and shard-unaware constructors always use None.
    let shards_none_field = if config.sharded {
        quote! {
            __autumn_shards: ::core::option::Option::None,
            __autumn_shard_lease: ::core::option::Option::None,
        }
    } else {
        quote! {}
    };

    // The self-routing sharded extractor populates this from the resolved ShardSet.
    let shards_some_field = if config.sharded {
        quote! {
            __autumn_shards: ::core::option::Option::Some(__shard_set),
            __autumn_shard_lease: ::core::clone::Clone::clone(&__seed.lease),
        }
    } else {
        quote! {}
    };

    // `from_shard(&ShardedDb)` carries the ShardSet from the ShardedDb so that
    // `across_tenants()` on a from_shard-built repo fans out / guards writes
    // exactly like the extractor path (it is the standard sharded constructor).
    let shards_from_db_field = if config.sharded {
        quote! {
            __autumn_shards: ::core::option::Option::Some(
                ::core::clone::Clone::clone(db.__autumn_shard_set()),
            ),
            __autumn_shard_lease: ::core::clone::Clone::clone(
                &db.__autumn_repository_seed().lease,
            ),
        }
    } else {
        quote! {}
    };

    // Broadcast field tokens — defined here so they are in scope for both
    // `across_tenants_method` (below) and the main struct/constructor block
    // (further down).  The full doc-comment version `bcast_struct_field` is
    // used only in the struct definition; the clone/none/state variants are
    // used in every constructor that builds a `Self { .. }` literal.
    let has_broadcasts = config.broadcasts;
    let bcast_struct_field = if has_broadcasts {
        quote! {
            /// Broadcast handle for live OOB fragment publishing (`broadcasts = "topic"`).
            /// `None` when the repository was built without an `AppState` (e.g. `with_pool_untracked`).
            __autumn_broadcast: ::std::option::Option<::autumn_web::channels::Broadcast>,
        }
    } else {
        quote! {}
    };
    let bcast_clone_field = if has_broadcasts {
        quote! { __autumn_broadcast: self.__autumn_broadcast.clone(), }
    } else {
        quote! {}
    };
    let bcast_field_none = if has_broadcasts {
        quote! { __autumn_broadcast: ::core::option::Option::None, }
    } else {
        quote! {}
    };
    let bcast_field_some_state = if has_broadcasts {
        quote! { __autumn_broadcast: ::std::option::Option::Some(state.broadcast()), }
    } else {
        quote! {}
    };

    let across_tenants_method = if config.tenant_scoped {
        if let Some(hooks_ident) = &config.hooks_type {
            let idempotency_clone_field = if commit_hooks_enabled {
                quote! {
                    idempotency: self.idempotency.clone(),
                }
            } else {
                quote! {}
            };
            quote! {
                pub fn across_tenants(&self) -> Self {
                    if ::core::cfg!(debug_assertions) {
                        ::autumn_web::reexports::tracing::warn!("across_tenants() called on tenant_scoped repository");
                    }
                    Self {
                        pool: self.pool.clone(),
                        hooks: <#hooks_ident as ::autumn_web::hooks::RepositoryHooksClone>::autumn_clone(&self.hooks),
                        #idempotency_clone_field
                        across_tenants: true,
                        #shards_clone_field
                        #bcast_clone_field
                        __autumn_read_route: self.__autumn_read_route.clone(),
                        __autumn_statement_timeout_ms: self.__autumn_statement_timeout_ms,
                        __autumn_slow_threshold: self.__autumn_slow_threshold,
                        __autumn_route: self.__autumn_route.clone(),
                    }
                }
            }
        } else {
            quote! {
                pub fn across_tenants(&self) -> Self {
                    if ::core::cfg!(debug_assertions) {
                        ::autumn_web::reexports::tracing::warn!("across_tenants() called on tenant_scoped repository");
                    }
                    Self {
                        pool: self.pool.clone(),
                        across_tenants: true,
                        #shards_clone_field
                        #bcast_clone_field
                        __autumn_read_route: self.__autumn_read_route.clone(),
                        __autumn_statement_timeout_ms: self.__autumn_statement_timeout_ms,
                        __autumn_slow_threshold: self.__autumn_slow_threshold,
                        __autumn_route: self.__autumn_route.clone(),
                    }
                }
            }
        }
    } else {
        quote! {}
    };

    // §1d: build a per-shard sub-repo for cross-shard read fan-out. Mirrors
    // `across_tenants()` but routes to a specific shard: pool = that shard's
    // primary, read route = that shard's `read_route()` (so replica routing /
    // fail-closed is honored, not silently forced to primary), and
    // `__autumn_shards = None` to stop recursion. The parent's statement timeout
    // and slow-query threshold are preserved so a fan-out scan respects the same
    // limits as an ordinary generated read. Only emitted for sharded +
    // tenant_scoped repos (the only ones that fan out).
    let for_shard_method = if config.sharded && config.tenant_scoped {
        let hooks_field = config.hooks_type.as_ref().map(|hooks_ident| {
            quote! {
                hooks: <#hooks_ident as ::autumn_web::hooks::RepositoryHooksClone>::autumn_clone(&self.hooks),
            }
        });
        let idempotency_field = if commit_hooks_enabled {
            quote! { idempotency: self.idempotency.clone(), }
        } else {
            quote! {}
        };
        quote! {
            #[doc(hidden)]
            fn __autumn_for_shard(&self, __shard: &::autumn_web::sharding::Shard) -> Self {
                Self {
                    pool: ::core::clone::Clone::clone(__shard.primary_pool()),
                    #hooks_field
                    #idempotency_field
                    across_tenants: true,
                    __autumn_shards: ::core::option::Option::None,
                    // The fan-out future acquires lazily after `__shard` is
                    // gone: hold its lease so the fleet keeps it open.
                    __autumn_shard_lease: __shard.lease(),
                    // Honor the shard's read routing (replica / fail-closed),
                    // but preserve an explicit parent primary-read override
                    // (`primary_reads` or `on_primary()`) so cross-shard
                    // read-your-writes is not silently sent to replicas (#1d).
                    __autumn_read_route: match self.__autumn_read_route {
                        ::autumn_web::repository::ReadRoute::Primary =>
                            ::autumn_web::repository::ReadRoute::Primary,
                        _ => __shard.read_route(),
                    },
                    __autumn_statement_timeout_ms: self.__autumn_statement_timeout_ms,
                    __autumn_slow_threshold: self.__autumn_slow_threshold,
                    // Re-tag the route label with this shard so per-shard DB
                    // metrics and slow-query logs attribute fan-out work to the
                    // shard executing it, not the originally-routed shard. A
                    // fleet database tags `shard=fleet`, never its own name,
                    // so a tenant fleet cannot explode metric cardinality.
                    __autumn_route: ::autumn_web::sharding::reshard_route_label(
                        self.__autumn_route.as_deref(),
                        __shard.metric_label(),
                    ),
                    // Shard sub-repos are used for read fan-out only; mutations
                    // broadcast from the parent, not the per-shard instance.
                    #bcast_field_none
                }
            }
        }
    } else {
        quote! {}
    };

    // Bridge the repository's tenant/soft-delete config to the target model's
    // `__autumn_preload_retain` (generated by `#[model]`, which cannot see
    // `#[repository]` flags). Emitted as inherent associated fns that override
    // the default-`false` `AutumnPreloadScopeExt` blanket impl. Only the
    // enabled flags are emitted, so a non-scoped repository adds nothing and
    // preload scoping then matches finder behavior exactly.
    let preload_scope_impl = {
        let mut scope_fns: Vec<proc_macro2::TokenStream> = Vec::new();
        if config.soft_delete {
            scope_fns.push(quote! {
                #[doc(hidden)]
                #[must_use]
                pub fn __autumn_repo_soft_delete_scope() -> bool {
                    true
                }
            });
        }
        if config.tenant_scoped {
            scope_fns.push(quote! {
                #[doc(hidden)]
                #[must_use]
                pub fn __autumn_repo_tenant_scope() -> bool {
                    true
                }
            });
        }
        if scope_fns.is_empty() {
            quote! {}
        } else {
            quote! {
                impl #model_name {
                    #(#scope_fns)*
                }
            }
        }
    };

    // Bridge this repository to the many-to-many mutation traits `#[model]`
    // generates for `#[has_many(Target, through = ...)]` associations on
    // `#model_name` (see `M2mConnSource`). Emitted unconditionally — cheap when
    // the model has no `through =` associations, since nothing calls it — so it
    // needs only its own model and write-connection helper.
    // The tenant a `#[votable]` `react()` / `reaction_of()` must filter its target
    // lookup on, resolved with the idiom the derived queries use:
    // `across_tenants()` opts out, and a missing context fails closed.
    // §1d parity for reactions: on a sharded repository `across_tenants()` cannot
    // target a single shard's connection, so `react()` would mutate — and
    // `reaction_of()` silently read — whichever shard backs the routed pool.
    // Reject as the derived-write and preload guards do, but key off the runtime
    // `across_tenants` flag alone (the grouped-aggregate stance, not the older
    // `__autumn_shards.is_some()` conjunction): a repo built without shard context
    // (`with_pool_untracked`) would otherwise slip past and silently hit whichever
    // single pool backs it. Empty unless sharded and tenant-scoped.
    let m2m_cross_shard_guard = if config.sharded && config.tenant_scoped {
        quote! {
            if self.across_tenants {
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::bad_request_msg(
                        "cross-shard reactions are not supported: across_tenants() on a \
                         sharded repository cannot target a single shard; scope to a \
                         tenant first"
                    )
                );
            }
        }
    } else {
        quote! {}
    };
    let m2m_tenant_scope_body = if config.tenant_scoped {
        quote! {
            #m2m_cross_shard_guard
            if self.across_tenants {
                ::core::result::Result::Ok(::core::option::Option::None)
            } else {
                match ::autumn_web::__private::current_tenant_string()
                {
                    ::core::option::Option::Some(t) => {
                        ::core::result::Result::Ok(::core::option::Option::Some(t))
                    }
                    ::core::option::Option::None => {
                        ::core::result::Result::Err(
                            ::autumn_web::AutumnError::internal_server_error_msg(
                                "no tenant context was established"
                            )
                        )
                    }
                }
            }
        }
    } else {
        quote! { ::core::result::Result::Ok(::core::option::Option::None) }
    };

    let m2m_soft_delete = config.soft_delete;
    let m2m_conn_source_impl = quote! {
        impl ::autumn_web::repository::M2mConnSource for #pg_name {
            type Model = #model_name;

            async fn __autumn_m2m_write_conn(
                &self,
            ) -> ::autumn_web::AutumnResult<
                ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Object<
                    ::autumn_web::RuntimeConnection,
                >,
            > {
                self.__autumn_acquire_conn().await
            }

            // Read-only association/reaction accessors (`#[votable]`'s
            // `reaction_of()`) route exactly like every other generated read:
            // through the repository's `ReadRoute` snapshot, without marking
            // the read-your-writes pin.
            async fn __autumn_m2m_read_conn(
                &self,
            ) -> ::autumn_web::AutumnResult<
                ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Object<
                    ::autumn_web::RuntimeConnection,
                >,
            > {
                self.__autumn_acquire_read_conn().await
            }

            // `#[votable]` target scoping: `Some(tenant)` for a tenant_scoped
            // repository in a tenant context, `None` for a non-scoped one and
            // for `across_tenants()`, `Err` when scoped with no context.
            fn __autumn_m2m_tenant_scope(
                &self,
            ) -> ::autumn_web::AutumnResult<::core::option::Option<::std::string::String>> {
                #m2m_tenant_scope_body
            }

            // `#[commentable]` parent check: this repository's own rule (#2284).
            fn __autumn_m2m_soft_delete(&self) -> ::core::option::Option<bool> {
                ::core::option::Option::Some(#m2m_soft_delete)
            }
        }
    };

    // `preload` publishes this as an ambient task-local so a tenant-scoped
    // repository's `across_tenants()` choice reaches the (recursive) target
    // retains and skips the tenant predicate there too — matching finders.
    let preload_across_expr = if config.tenant_scoped {
        quote! { self.across_tenants }
    } else {
        quote! { false }
    };

    // §1d: cross-shard reject for preload. Empty unless sharded + tenant_scoped.
    let preload_cross_shard_guard = if config.sharded && config.tenant_scoped {
        quote! {
            if self.across_tenants && self.__autumn_shards.is_some() {
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::bad_request_msg(
                        "cross-shard preload is not supported: \
                         associations cannot be loaded from a single routed \
                         connection across shards; preload per shard instead"
                    )
                );
            }
        }
    } else {
        quote! {}
    };

    let with_pool_method = {
        let hooks_field = config.hooks_type.as_ref().map_or_else(
            || quote! {},
            |hooks_ident| {
                quote! {
                    hooks: <#hooks_ident as ::autumn_web::hooks::RepositoryHooksDefault>::autumn_default(),
                }
            },
        );
        let idempotency_field = if commit_hooks_enabled {
            quote! { idempotency: ::core::option::Option::None, }
        } else {
            quote! {}
        };
        let register_hooks = if commit_hooks_enabled {
            quote! { Self::__autumn_register_repository_commit_hooks(); }
        } else {
            quote! {}
        };
        // #1274: snapshot the shard's read route so read-only methods reach
        // the shard's replica when one is healthy, mirroring the non-shard
        // `read_route_init` below. `primary_reads` still pins reads to the
        // shard primary at compile time.
        let from_shard_read_route = if config.primary_reads {
            quote! { ::autumn_web::repository::ReadRoute::Primary }
        } else {
            quote! { ::core::clone::Clone::clone(&__seed.read_route) }
        };
        let from_shard_reads_doc = if config.primary_reads {
            quote! {
                #[doc = "This repository is declared `primary_reads`, so reads stay on the shard's primary pool."]
            }
        } else {
            quote! {
                #[doc = "Read-only methods route to the shard's read replica when one is configured and healthy (honoring the shard's `replica_fallback` policy); mutating methods always use the shard's primary. Pin a single call chain to the primary with [`on_primary`](Self::on_primary)."]
            }
        };
        // When `broadcasts` is configured the test-helper constructor must be
        let test_ctor_method = if has_broadcasts {
            quote! {
                /// Construct this repository with an explicit broadcast handle.
                ///
                /// For use in tests only — simulates what `FromRequestParts<AppState>` does
                /// when building a repository that can publish OOB live fragments.
                #[doc(hidden)]
                #[must_use]
                pub fn __autumn_test_with_broadcast(
                    pool: ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
                        ::autumn_web::RuntimeConnection,
                    >,
                    broadcast: ::autumn_web::channels::Broadcast,
                ) -> Self {
                    #register_hooks
                    Self {
                        pool,
                        #hooks_field
                        #idempotency_field
                        #tenant_init_field
                        #shards_none_field
                        __autumn_read_route: ::autumn_web::repository::ReadRoute::Primary,
                        __autumn_statement_timeout_ms: ::core::option::Option::None,
                        __autumn_slow_threshold: ::std::time::Duration::from_millis(500),
                        __autumn_route: ::core::option::Option::None,
                        __autumn_broadcast: ::core::option::Option::Some(broadcast),
                    }
                }
            }
        } else {
            quote! {}
        };
        quote! {
            /// Construct this repository from a [`ShardedDb`](::autumn_web::sharding::ShardedDb)
            /// extractor, preserving the full request instrumentation — statement
            /// timeout, slow-query threshold, and route metric label — from the
            /// shard context:
            ///
            /// ```rust,ignore
            /// #[post("/bookmarks")]
            /// async fn create(db: ShardedDb, Json(body): Json<Body>) -> AutumnResult<Json<Bookmark>> {
            ///     let repo = BookmarkRepository::from_shard(&db);
            ///     // repo carries the same timeout / slow-query / route label as `db`
            ///     let bookmark = repo.save(&body.into()).await?;
            ///     Ok(Json(bookmark))
            /// }
            /// ```
            ///
            #from_shard_reads_doc
            ///
            /// Use this constructor as the standard way to build a repository on
            /// a shard; prefer [`with_pool_untracked`](Self::with_pool_untracked)
            /// only when you intentionally want to bypass request instrumentation.
            #[must_use]
            pub fn from_shard(db: &::autumn_web::sharding::ShardedDb) -> Self {
                #register_hooks
                let __seed = db.__autumn_repository_seed();
                Self {
                    pool: ::core::clone::Clone::clone(&__seed.pool),
                    #hooks_field
                    #idempotency_field
                    #tenant_init_field
                    #shards_from_db_field
                    __autumn_read_route: #from_shard_read_route,
                    __autumn_statement_timeout_ms: __seed.statement_timeout_ms,
                    __autumn_slow_threshold: __seed.slow_query_threshold,
                    __autumn_route: ::core::clone::Clone::clone(&__seed.route),
                    #bcast_field_none
                }
            }

            /// Construct this repository over an explicit pool, **bypassing**
            /// request instrumentation.
            ///
            /// Statement timeout, slow-query threshold, and route metric labels
            /// are reset to framework defaults (the timeout of the database role,
            /// 500 ms threshold, no route label).  Prefer [`from_shard`](Self::from_shard) when
            /// you have a [`ShardedDb`](::autumn_web::sharding::ShardedDb)
            /// available; use this constructor only when you need an explicit
            /// pool without any request context:
            ///
            /// ```rust,ignore
            /// let repo = BookmarkRepository::with_pool_untracked(pool.clone());
            /// ```
            #[must_use]
            pub fn with_pool_untracked(
                pool: ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
                    ::autumn_web::RuntimeConnection,
                >,
            ) -> Self {
                #register_hooks
                Self {
                    pool,
                    #hooks_field
                    #idempotency_field
                    #tenant_init_field
                    #shards_none_field
                    __autumn_read_route: ::autumn_web::repository::ReadRoute::Primary,
                    __autumn_statement_timeout_ms: ::core::option::Option::None,
                    __autumn_slow_threshold: ::std::time::Duration::from_millis(500),
                    __autumn_route: ::core::option::Option::None,
                    #bcast_field_none
                }
            }

            #test_ctor_method
        }
    };

    // #971: snapshot the read-routing decision once per extraction. The
    // `primary_reads` attribute pins read-after-write-sensitive aggregates
    // to the primary at compile time; otherwise the route follows
    // `AppState::read_pool` semantics (replica when healthy, primary
    // fallback or fail-fast per the configured `replica_fallback` policy).
    let read_route_init = if config.primary_reads {
        quote! {
            let __autumn_read_route = ::autumn_web::repository::ReadRoute::Primary;
        }
    } else {
        quote! {
            let __autumn_read_route =
                ::autumn_web::repository::ReadRoute::from_state(state);
        }
    };

    // #2586: `docs/guide/forms.md` promises the model's `#[validate]` rules
    // hold on every write path — a form, an API endpoint, a seed, a job, a CSV
    // import. Only the generated REST handlers ran them, so a caller reaching
    // the repository directly bypassed the model entirely. These fragments put
    // them on the insert path itself, after `#[normalize]` canonicalizes the
    // payload and before the `before_create` hook, exactly as the guide states.
    //
    // Update paths are deliberately untouched: they keep the documented
    // hooked / `validate_on_update = fetch` / blind table.
    let validate_insert_new = {
        let call = maybe_validate_insert(&quote! { new });
        quote! { #call?; }
    };
    let validate_row_result = maybe_validate_insert(&quote! { __autumn_row });
    let validate_item_result = maybe_validate_insert(&quote! { &item });
    let validate_insert_each_row = {
        let call = maybe_validate_insert(&quote! { __autumn_row });
        quote! {
            // Every row is checked before any row is written, so a rejected
            // batch leaves nothing behind.
            for __autumn_row in new {
                #call?;
            }
        }
    };

    let CrudBodies {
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
    } = match emit_crud_bodies(
        &config,
        &CrudBodiesInputs {
            pg_name: &pg_name,
            sd_filter: &sd_filter,
            read_route_init: &read_route_init,
            validate_row_result: &validate_row_result,
            validate_item_result: &validate_item_result,
            cc_has: &cc_has,
            cc_serialize: &cc_serialize,
            cc_capture: &cc_capture,
            cc_capture_many: &cc_capture_many,
            cc_after_insert: &cc_after_insert,
            cc_after_insert_chunk: &cc_after_insert_chunk,
            cc_after_update: &cc_after_update,
            cc_after_update_chunk: &cc_after_update_chunk,
            cc_after_upsert_chunk: &cc_after_upsert_chunk,
            cc_before_delete: &cc_before_delete,
            cc_before_delete_chunk: &cc_before_delete_chunk,
            tenant_struct_field: &tenant_struct_field,
            tenant_clone_field: &tenant_clone_field,
            tenant_init_field: &tenant_init_field,
            shards_struct_field: &shards_struct_field,
            shards_clone_field: &shards_clone_field,
            shards_none_field: &shards_none_field,
            bcast_struct_field: &bcast_struct_field,
            bcast_clone_field: &bcast_clone_field,
            bcast_field_some_state: &bcast_field_some_state,
            cascade: &cascade,
        },
    ) {
        Ok(bodies) => bodies,
        Err(compile_err) => return compile_err,
    };

    // §1d: cross-shard write guard.  When `sharded + tenant_scoped`, writes
    // that arrive with `across_tenants = true` AND `__autumn_shards.is_some()`
    // cannot be safely fanned-out (no cross-shard transaction semantics), so we
    // return a clear error instead of silently hitting only one shard. Shared
    // by the core write bodies below and the `upsert_many` body further down.
    let cross_shard_write_guard = if config.sharded && config.tenant_scoped {
        quote! {
            if self.across_tenants {
                if self.__autumn_shards.is_some() {
                    return ::core::result::Result::Err(
                        ::autumn_web::AutumnError::bad_request_msg(
                            "cross-shard writes are not supported: \
                             across_tenants() cannot be used for mutation \
                             on a sharded repository"
                        )
                    );
                }
            }
        }
    } else {
        quote! {}
    };

    // ── #1325 counter-cache repair ──────────────────────────────────────────
    //
    // Recompute the maintained columns from the source of truth. Idempotent by
    // construction — the column is assigned a `COUNT(*)`, never adjusted — so it is
    // both the backfill for a table adopting the column and the repair for drift
    // from writes that bypassed the repository.
    //
    // Always emitted: for a model with no counter cache the spec slice is empty, so
    // the method is a zero-statement no-op returning 0 rather than a missing method
    // the caller must feature-detect.
    let counter_cache_recompute_methods = quote! {
        /// Recompute every counter cache this model maintains, for **all**
        /// parent rows, from the source of truth (#1325).
        ///
        /// Idempotent: running it twice leaves the same values. Returns the
        /// number of parent rows updated, summed across every counter-cached
        /// association (0 when the model declares none).
        ///
        /// # Errors
        ///
        /// Propagates any database error from the recompute `UPDATE`s.
        pub async fn recompute_counter_caches(&self) -> ::autumn_web::AutumnResult<usize> {
            // A repair sweep is a write: reject it under `across_tenants()` on a
            // sharded repository, where it would silently touch one arbitrary
            // shard while promising every parent row (matching `restore`/`purge`).
            #cross_shard_write_guard
            let mut conn = self.__autumn_acquire_conn().await?;
            ::autumn_web::repository::counter_cache_recompute(
                &mut conn,
                #cc_specs,
                ::core::option::Option::None,
            )
            .await
        }

        /// Recompute every counter cache this model maintains for a **single**
        /// parent row (#1325), leaving every other parent untouched.
        ///
        /// # Errors
        ///
        /// Propagates any database error from the recompute `UPDATE`s.
        pub async fn recompute_counter_caches_for(
            &self,
            parent_id: i64,
        ) -> ::autumn_web::AutumnResult<usize> {
            #cross_shard_write_guard
            let mut conn = self.__autumn_acquire_conn().await?;
            ::autumn_web::repository::counter_cache_recompute(
                &mut conn,
                #cc_specs,
                ::core::option::Option::Some(parent_id),
            )
            .await
        }
    };

    // ── #1369 / #1716: wrap the seven write bodies ──────────────────────
    //
    // The cascade, the commit-hook envelope and the inline broadcast tokens all
    // rewrite the same seven method bodies in sequence. The emitter lives in
    // `emit_write_bodies` below; see the note on that function for why.
    let WriteBodies {
        save_body,
        update_body,
        delete_body,
        save_many_body,
        save_many_skip_invalid_body,
        update_many_body,
        delete_many_body,
    } = match emit_write_bodies(
        &config,
        WriteBodies {
            save_body,
            update_body,
            delete_body,
            save_many_body,
            save_many_skip_invalid_body,
            update_many_body,
            delete_many_body,
        },
        &WriteBodyInputs {
            sd_filter: &sd_filter,
            cross_shard_write_guard: &cross_shard_write_guard,
            cc_serialize: &cc_serialize,
            cc_before_delete: &cc_before_delete,
            validate_insert_new: &validate_insert_new,
            validate_insert_each_row: &validate_insert_each_row,
        },
    ) {
        Ok(bodies) => bodies,
        Err(compile_err) => return compile_err,
    };

    #[cfg(feature = "api")]
    let route_hook_registration = if commit_hooks_enabled {
        quote! { #pg_name::__autumn_register_repository_commit_hooks(); }
    } else {
        quote! {}
    };
    // #1367: tell the comment router that this model's queries route through a
    // shard. The model macro cannot see this attribute, and a sharded
    // repository does NOT imply a `#[shard_key]` on the model, so the fact has
    // to be published from here or the router's guard misses the shape
    // entirely and serves the model from the control pool.
    let facts_model_name = &config.model_name;
    let (facts_sharded, facts_tenant_scoped, facts_soft_delete) =
        (config.sharded, config.tenant_scoped, config.soft_delete);
    // Registered for EVERY repository, not only the opted-in ones: the router
    // has to distinguish "this repository opted out" from "no repository said
    // anything", and only an unconditional entry can tell those apart.
    let sharded_inventory_registration = quote! {
        ::autumn_web::reexports::inventory::submit! {
            ::autumn_web::commentable::RepositoryFacts {
                model: || ::core::any::type_name::<#facts_model_name>(),
                sharded: #facts_sharded,
                tenant_scoped: #facts_tenant_scoped,
                soft_delete: #facts_soft_delete,
            }
        }
    };
    // ── Architecture-graph node (#1747) ─────────────────────────────────
    // A repository states its model outright, so this is the one edge in the
    // graph that is a declaration rather than a name match. The generated
    // `Pg*` implementation name is published alongside the trait name because
    // that is what a handler writes when it takes the repository as an
    // extractor — the strongest evidence a route touches this model.
    let graph_api_path = config.api_path.clone().unwrap_or_default();
    let graph_inventory_registration = {
        let trait_name_lit = trait_name.to_string();
        let pg_name_lit = pg_name.to_string();
        let model_name_lit = config.model_name.to_string();
        let crate_version = autumn_macros_support::graph::crate_version();
        quote! {
            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::graph::RepositoryGraphDescriptor {
                    repository: #trait_name_lit,
                    implementation: #pg_name_lit,
                    model: #model_name_lit,
                    table: #table_name,
                    api: #graph_api_path,
                    module_path: ::core::module_path!(),
                    crate_version: #crate_version,
                    file: ::core::file!(),
                    line: ::core::line!(),
                }
            }
        }
    };
    // ── Console REPL registration (#2148) ───────────────────────────────
    // Expands to nothing unless autumn-web has the `repl` feature.
    let repl_registration = {
        let trait_name_lit = trait_name.to_string();
        let model_name_lit = config.model_name.to_string();
        quote! {
            ::autumn_web::__autumn_register_repl_repository!(
                #trait_name,
                #pg_name,
                #model_name,
                #trait_name_lit,
                #model_name_lit
            );
        }
    };
    // #2319: this repository records no revision. If a ledgered repository
    // owns the table, refuse the write connection. Generated reads use the read
    // connection. `with_lock`, `find_or_create_by_*` and counter recomputes use
    // the write connection, so they refuse too.
    let unledgered_write_guard = if config.ledgered {
        quote! {}
    } else {
        quote! {
            ::autumn_web::ledger::refuse_out_of_band_write(
                #table_name,
                "a repository that is not ledgered",
            )?;
        }
    };
    // #2319: marks this table as ledgered. Raw-SQL framework paths read the
    // mark and refuse to write to it.
    let ledgered_table_registration = if config.ledgered {
        quote! {
            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::__private::LedgeredTableDescriptor { table: #table_name }
            }
        }
    } else {
        quote! {}
    };
    let versioned_inventory_registration = if config.versioned {
        quote! {
            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::__private::VersionedRepositoryDescriptor
            }
        }
    } else {
        quote! {}
    };

    // ── #1342: declarative retention sweeps ─────────────────────────────
    //
    // `retention(...)` compiles to a batched sweep method plus a companion
    // `TaskInfo` builder (mirroring `#[scheduled]`'s `__autumn_task_info_*`
    // pattern) and an `inventory::submit!` descriptor, so the sweep is
    // auto-collected by `autumn_web::retention::collect_retention_tasks()`
    // at boot with zero `tasks![...]` wiring and zero hand-written SQL.
    //
    // The emitter lives in `crate::retention`: a sweep is a scheduled
    // background job, not part of the repository's read/write surface.
    #[cfg(not(feature = "retention"))]
    let (retention_sweep_methods, retention_inventory_registration) =
        (TokenStream::new(), TokenStream::new());
    #[cfg(feature = "retention")]
    let (retention_sweep_methods, retention_inventory_registration) =
        crate::retention::emit_retention(
            &config,
            &crate::retention::RetentionInputs {
                model_name,
                pg_name: &pg_name,
                table_ident: &table_ident,
                table_name,
                cc_specs: &cc_specs,
                cc_has: &cc_has,
                cc_serialize: &cc_serialize,
            },
        );

    let QuerySurface {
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
    } = emit_query_surface(
        &config,
        &QuerySurfaceInputs {
            pg_name: &pg_name,
            owner_col_ident: owner_col_ident.as_ref(),
            sd_filter: &sd_filter,
            cross_shard_write_guard: &cross_shard_write_guard,
            grouped_aggregate_specs: &grouped_aggregate_specs,
            find_or_create_specs: &find_or_create_specs,
        },
    );

    // ── Build API handlers (when `api = "/path"` is present) ────────────
    //
    // The emitter lives in `crate::api`: it is the HTTP surface, not the
    // database one, and keeping it here made `repository_macro` carry ~1,100
    // lines that a repository with no `api` key never uses.
    #[cfg(not(feature = "api"))]
    let api_handlers = TokenStream::new();
    #[cfg(feature = "api")]
    let api_handlers = crate::api::emit_api_handlers(
        &config,
        &crate::api::ApiInputs {
            model_name,
            new_name: &new_name,
            update_name: &update_name,
            pg_name: &pg_name,
            route_hook_registration: &route_hook_registration,
            vis,
        },
    );

    let ReadSurface {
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
    } = emit_read_surface(
        &config,
        &ReadSurfaceInputs {
            owner_col_ident: owner_col_ident.as_ref(),
            sd_filter: &sd_filter,
            cross_shard_write_guard: &cross_shard_write_guard,
            cc_before_delete: &cc_before_delete,
            cc_before_restore: &cc_before_restore,
            upsert_many_body: &upsert_many_body,
            cc_has: &cc_has,
        },
    );

    // ── VersionedRecord impl (issue #700) ────────────────────────
    // When versioned = true, generate `impl VersionedRecord for Model` so
    // that the write paths (which call <Model as VersionedRecord>::…) compile.
    let versioned_record_impl = if config.versioned && !config.no_versioned_record_impl {
        let sensitive_cols = match parse_version_history_sensitive(&trait_def.attrs) {
            Ok(cols) => cols,
            Err(err) => return err.to_compile_error(),
        };
        // #1699: the ledger promises that as-of reconstruction is byte-for-byte
        // identical to what a live query would have returned. A redacted column
        // cannot be reconstructed, so the promise would be unprovable — reject
        // the combination rather than ship a guarantee with a silent hole.
        if config.ledgered && !sensitive_cols.is_empty() {
            return syn::Error::new(
                proc_macro2::Span::call_site(),
                "#[version_history(sensitive = [...])] is incompatible with ledgered = true: \
                 a ledgered entity's as-of reconstruction must be byte-for-byte identical to \
                 what a live query would have returned, and a redacted column cannot be \
                 reconstructed. Drop `ledgered = true` to keep redaction, or drop the \
                 `sensitive` list and keep the column out of the model (or behind at-rest \
                 encryption, which the ledger snapshots as ciphertext)",
            )
            .to_compile_error();
        }
        let sensitive_ts = if sensitive_cols.is_empty() {
            quote! { &[] }
        } else {
            let col_lits: Vec<_> = sensitive_cols.iter().map(|c| quote! { #c }).collect();
            quote! { &[#(#col_lits),*] }
        };
        let tenant_id_method = if config.tenant_scoped {
            quote! {
                fn version_tenant_id(&self) -> ::core::option::Option<&str> {
                    ::autumn_web::version_history::VersionTenantIdValue::version_tenant_id(&self.tenant_id)
                }
            }
        } else {
            quote! {}
        };
        quote! {
            impl ::autumn_web::version_history::VersionedRecord for #model_name {
                fn version_table_name() -> &'static str {
                    #table_name
                }
                fn version_record_id(&self) -> i64 {
                    self.id
                }
                fn version_column_values(&self) -> ::autumn_web::reexports::serde_json::Value {
                    let mut __vh_value = ::autumn_web::reexports::serde_json::to_value(self)
                        .unwrap_or(::autumn_web::reexports::serde_json::Value::Object(Default::default()));
                    // Columns opted into `versioned_ciphertext` (#805) store
                    // ciphertext here; columns left as the default are excluded
                    // from this snapshot via `version_sensitive_columns()`.
                    ::autumn_web::encryption::encrypt_versioned_columns_in_value(
                        #table_name,
                        &mut __vh_value,
                    );
                    __vh_value
                }
                fn version_sensitive_columns() -> &'static [&'static str] {
                    // Merge declared sensitive columns with at-rest encrypted
                    // columns (#805) so version history never records plaintext.
                    static __VH_SENSITIVE: ::std::sync::OnceLock<::std::vec::Vec<&'static str>> =
                        ::std::sync::OnceLock::new();
                    __VH_SENSITIVE
                        .get_or_init(|| {
                            let declared: &[&'static str] = #sensitive_ts;
                            let mut cols: ::std::vec::Vec<&'static str> = declared.to_vec();
                            ::autumn_web::encryption::merge_encrypted_columns_for_table(
                                #table_name,
                                &mut cols,
                            );
                            // #1771: a confidential column is sensitive too, so a
                            // revision records that it changed, never the envelope.
                            ::autumn_web::confidential::merge_confidential_columns_for_table(
                                #table_name,
                                &mut cols,
                            );
                            cols
                        })
                        .as_slice()
                }
                #tenant_id_method
            }
        }
    } else {
        quote! {}
    };

    // ── LedgeredRecord impl (issue #1699) ────────────────────────
    // Carries the model's valid-time source. Everything else the ledger needs
    // comes from `VersionedRecord`, which `ledgered` implies.
    let ledgered_record_impl = if config.ledgered {
        let valid_from_method = config.ledger_valid_time.as_ref().map(|column| {
            let column_ident = format_ident!("{}", column);
            quote! {
                fn ledger_valid_from(&self) -> ::core::option::Option<
                    ::autumn_web::time::Timestamp
                > {
                    ::autumn_web::ledger::LedgerValidTimeValue::ledger_valid_from(&self.#column_ident)
                }
            }
        });
        // #2319: one typed source for the chain's tenant. Only `String`
        // implements `LedgerTenantColumn`, so a nullable column does not compile.
        let tenant_method = config.tenant_scoped.then(|| {
            quote! {
                fn ledger_tenant_id(&self) -> ::core::option::Option<&str> {
                    ::core::option::Option::Some(
                        ::autumn_web::ledger::LedgerTenantColumn::ledger_tenant_id(&self.tenant_id),
                    )
                }
            }
        });
        // #2326: the snapshot schema version, and the hook that converts an older one.
        let schema_version = config.ledger_schema_version;
        let schema_version_item = (schema_version > 1).then(|| {
            quote! { const LEDGER_SCHEMA_VERSION: u32 = #schema_version; }
        });
        let upcast_method = config.ledger_upcast.as_ref().map(|path| {
            quote! {
                fn ledger_upcast(
                    from_version: u32,
                    snapshot: &mut ::autumn_web::reexports::serde_json::Value,
                ) -> ::core::result::Result<(), ::std::string::String> {
                    #path(from_version, snapshot)
                }
            }
        });
        quote! {
            impl ::autumn_web::ledger::LedgeredRecord for #model_name {
                #valid_from_method
                #tenant_method
                #schema_version_item
                #upcast_method
            }
        }
    } else {
        quote! {}
    };

    // ── Versioned history (issue #700) ────────────────────────────
    // When versioned = true, generate a `version_history` associated
    // function on the repository struct that queries _autumn_version_history.
    let version_history_tenant_setup = if config.tenant_scoped {
        quote! {
            let __version_history_tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let __version_history_tenant_id = __version_history_tenant_id.as_deref();
        }
    } else {
        quote! {
            let __version_history_tenant_id: ::core::option::Option<&str> = ::core::option::Option::None;
        }
    };

    // §1d: cross-shard reject for version_history (keyed by a single, per-shard
    // -ambiguous record_id and paginated). Empty unless sharded + tenant_scoped.
    let version_history_cross_shard_guard = if config.sharded && config.tenant_scoped {
        quote! {
            if self.across_tenants && self.__autumn_shards.is_some() {
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::bad_request_msg(
                        "cross-shard version_history is not supported: \
                         record ids are unique only within a shard; \
                         query a specific shard instead"
                    )
                );
            }
        }
    } else {
        quote! {}
    };

    // #1996: version-history read fork. The Postgres and SQLite arms differ in three
    // ways that must be forked through `backend_select!`, so each arm names its own
    // diesel types and SQL and the unselected arm is never type-checked:
    //   1. the `recorded_at` column type — Postgres `Timestamptz` has no
    //      `FromSql<_, Sqlite>`, so SQLite uses `TimestamptzSqlite`;
    //   2. the raw SQL casts — `COUNT(*)::bigint`, `$n::text`, `$n::timestamptz`,
    //      and `changes::text` are Postgres-only and SQLite rejects them;
    //   3. the timestamp-filter bind types (`Nullable<Timestamptz>` against
    //      `Nullable<TimestamptzSqlite>`).
    // The count row struct and the row-to-`VersionEntry` mapping are
    // backend-agnostic, so they are built once here and spliced into both arms.
    let vh_count_struct = quote! {
        #[derive(::autumn_web::reexports::diesel::QueryableByName)]
        struct __AutumnVersionHistoryCount {
            #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
            count: i64,
        }
    };
    let vh_map_rows = quote! {
        raw_rows
            .into_iter()
            .map(|row| {
                let op = match row.op.as_str() {
                    "insert" => ::autumn_web::version_history::VersionOp::Insert,
                    "delete" => ::autumn_web::version_history::VersionOp::Delete,
                    _ => ::autumn_web::version_history::VersionOp::Update,
                };
                let changes: Vec<::autumn_web::version_history::ColumnChange> =
                    ::autumn_web::reexports::serde_json::from_str(&row.changes)
                        .unwrap_or_default();
                ::autumn_web::version_history::VersionEntry {
                    id: row.id,
                    table_name: row.table_name,
                    record_id: row.record_id,
                    op,
                    actor: row.actor,
                    request_id: row.request_id,
                    changes,
                    recorded_at: row.recorded_at,
                }
            })
            .collect::<Vec<::autumn_web::version_history::VersionEntry>>()
    };

    // ── Ledger query surface (issue #1699) ───────────────────────
    // `ledger_revisions` is the one SQL read; as-of, diff, verify and head are
    // pure functions over its result, so every one of them sees the same
    // ordering, tenant scope and shard rules by construction.
    let ledger_tenant_setup = if config.tenant_scoped {
        quote! {
            let __ledger_tenant_id = if self.across_tenants {
                ::core::option::Option::None
            } else {
                let t = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg("Query scoped to tenant, but no tenant context was established"))?;
                ::core::option::Option::Some(t)
            };
            let __ledger_tenant_id = __ledger_tenant_id.as_deref();
        }
    } else {
        quote! {
            let __ledger_tenant_id: ::core::option::Option<&str> = ::core::option::Option::None;
        }
    };
    // A chain is per (tenant, record): two tenants' rows can share a `record_id`,
    // and an unscoped read would interleave their revisions into one sequence —
    // 1,1,2,2,… — which `verify_chain` correctly reports as `DuplicateSeq` on
    // history nobody touched. Refuse the read rather than manufacture tamper
    // evidence. Same reasoning as the shard guard below, one level up.
    let ledger_cross_tenant_guard = if config.tenant_scoped {
        quote! {
            if self.across_tenants {
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::bad_request_msg(
                        "cross-tenant ledger reads are not supported: a revision chain \
                         is per (tenant, record), and two tenants' rows may share a \
                         record id, so an unscoped read would interleave their chains. \
                         Read the ledger inside a tenant scope instead"
                    )
                );
            }
        }
    } else {
        quote! {}
    };
    let ledger_cross_shard_guard = if config.sharded && config.tenant_scoped {
        quote! {
            if self.__autumn_shards.is_some() && self.across_tenants {
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::bad_request_msg(
                        "cross-shard ledger reads are not supported: \
                         record ids are unique only within a shard; \
                         query a specific shard instead"
                    )
                );
            }
        }
    } else {
        quote! {}
    };
    let ledger_map_rows = quote! {
        {
            let mut __out: ::std::vec::Vec<::autumn_web::ledger::LedgerRevision> =
                ::std::vec::Vec::with_capacity(raw_rows.len());
            for row in raw_rows {
                let op = match row.op.as_str() {
                    "insert" => ::autumn_web::version_history::VersionOp::Insert,
                    "delete" => ::autumn_web::version_history::VersionOp::Delete,
                    _ => ::autumn_web::version_history::VersionOp::Update,
                };
                // A snapshot that no longer parses is itself evidence the row was
                // tampered with, so it is an error rather than a silent default:
                // returning `{}` here would let `ledger_as_of` reconstruct an
                // empty record and call it history.
                let snapshot: ::autumn_web::reexports::serde_json::Value =
                    ::autumn_web::ledger::parse_stored_snapshot(
                        #table_name, record_id, row.seq, &row.snapshot,
                    )?;
                __out.push(::autumn_web::ledger::LedgerRevision {
                    id: row.id,
                    table_name: row.table_name,
                    tenant_id: row.tenant_id.map(::autumn_web::tenancy::TenantId::from),
                    record_id: row.record_id,
                    seq: row.seq,
                    op,
                    actor: row.actor,
                    request_id: row.request_id,
                    snapshot,
                    valid_from: row.valid_from,
                    recorded_at: row.recorded_at,
                    prev_hash: row.prev_hash,
                    hash: row.hash,
                });
            }
            __out
        }
    };
    // Single-row counterpart of `ledger_map_rows`, for the bounded
    // `__autumn_ledger_revision_at` lookup: the same per-row mapping (op
    // decode, snapshot parse-or-error), applied to at most one `raw_row`
    // instead of folded over a whole `raw_rows` chain.
    let ledger_map_row_opt = quote! {
        match raw_row {
            ::core::option::Option::None => ::core::option::Option::None,
            ::core::option::Option::Some(row) => {
                let op = match row.op.as_str() {
                    "insert" => ::autumn_web::version_history::VersionOp::Insert,
                    "delete" => ::autumn_web::version_history::VersionOp::Delete,
                    _ => ::autumn_web::version_history::VersionOp::Update,
                };
                let snapshot: ::autumn_web::reexports::serde_json::Value =
                    ::autumn_web::ledger::parse_stored_snapshot(
                        #table_name, record_id, row.seq, &row.snapshot,
                    )?;
                ::core::option::Option::Some(::autumn_web::ledger::LedgerRevision {
                    id: row.id,
                    table_name: row.table_name,
                    tenant_id: row.tenant_id.map(::autumn_web::tenancy::TenantId::from),
                    record_id: row.record_id,
                    seq: row.seq,
                    op,
                    actor: row.actor,
                    request_id: row.request_id,
                    snapshot,
                    valid_from: row.valid_from,
                    recorded_at: row.recorded_at,
                    prev_hash: row.prev_hash,
                    hash: row.hash,
                })
            }
        }
    };
    // Maps the tagged UNION ALL result of the diff's paired bounded lookup
    // (`__autumn_ledger_diff_revisions_at`) back to (from, to) — same per-row
    // mapping as `ledger_map_row_opt`, keyed by the `which` discriminator
    // column instead of relying on result order (a `UNION ALL` gives no
    // ordering guarantee across its arms).
    let ledger_map_diff_rows = quote! {
        {
            let mut __from: ::core::option::Option<::autumn_web::ledger::LedgerRevision> =
                ::core::option::Option::None;
            let mut __to: ::core::option::Option<::autumn_web::ledger::LedgerRevision> =
                ::core::option::Option::None;
            for row in raw_rows {
                let op = match row.op.as_str() {
                    "insert" => ::autumn_web::version_history::VersionOp::Insert,
                    "delete" => ::autumn_web::version_history::VersionOp::Delete,
                    _ => ::autumn_web::version_history::VersionOp::Update,
                };
                let snapshot: ::autumn_web::reexports::serde_json::Value =
                    ::autumn_web::ledger::parse_stored_snapshot(
                        #table_name, record_id, row.seq, &row.snapshot,
                    )?;
                let revision = ::autumn_web::ledger::LedgerRevision {
                    id: row.id,
                    table_name: row.table_name,
                    tenant_id: row.tenant_id.map(::autumn_web::tenancy::TenantId::from),
                    record_id: row.record_id,
                    seq: row.seq,
                    op,
                    actor: row.actor,
                    request_id: row.request_id,
                    snapshot,
                    valid_from: row.valid_from,
                    recorded_at: row.recorded_at,
                    prev_hash: row.prev_hash,
                    hash: row.hash,
                };
                if row.which == "from" {
                    __from = ::core::option::Option::Some(revision);
                } else {
                    __to = ::core::option::Option::Some(revision);
                }
            }
            (__from, __to)
        }
    };

    // The live-row read is tenant-filtered only on a tenant-scoped repository:
    // a plain model has no `tenant_id` column to name.
    let ledger_live_row_query = if config.tenant_scoped {
        quote! {
            {
                let query = #table_ident::table.find(record_id);
                if let ::core::option::Option::Some(t) = __ledger_tenant_id {
                    query
                        .filter(#table_ident::tenant_id.eq(t))
                        .select(#model_name::as_select()).first::<#model_name>(&mut conn)
                        .await
                } else {
                    query.select(#model_name::as_select()).first::<#model_name>(&mut conn).await
                }
            }
        }
    } else {
        quote! {
            {
                let _ = __ledger_tenant_id;
                #table_ident::table
                    .find(record_id)
                    .select(#model_name::as_select()).first::<#model_name>(&mut conn)
                    .await
            }
        }
    };

    let ledger_query_impl = if config.ledgered {
        quote! {
            impl #pg_name {
                /// Every stored revision of one record, oldest first.
                ///
                /// Generated automatically for a `ledgered = true` repository.
                /// This is the raw chain: [`ledger_as_of`](Self::ledger_as_of),
                /// [`ledger_diff`](Self::ledger_diff),
                /// [`ledger_verify`](Self::ledger_verify) and
                /// [`ledger_head`](Self::ledger_head) are computed from it.
                ///
                /// # Errors
                ///
                /// Returns an error if the ledger table cannot be read, or if a
                /// stored snapshot is no longer valid JSON — which is itself
                /// evidence of out-of-band tampering.
                pub async fn ledger_revisions(
                    &self,
                    record_id: i64,
                ) -> ::autumn_web::AutumnResult<::std::vec::Vec<::autumn_web::ledger::LedgerRevision>> {
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl as _;

                    #ledger_cross_shard_guard
                    #ledger_cross_tenant_guard
                    #ledger_tenant_setup

                    let mut conn = self.__autumn_acquire_read_conn().await?;

                    // #1996-style backend fork: the Postgres arm keeps the
                    // `::text` / `$3::text` casts and `Timestamptz`; the SQLite
                    // arm drops every cast and uses `TimestamptzSqlite` (there
                    // is no `FromSql<Timestamptz, Sqlite>`). The row struct lives
                    // inside each arm so only the selected arm is type-checked.
                    let revisions: ::std::vec::Vec<::autumn_web::ledger::LedgerRevision> =
                        ::autumn_web::backend_select! {
                            pg => {{
                                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                                struct __AutumnLedgerRow {
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    table_name: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    tenant_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    record_id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    seq: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    op: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    actor: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    request_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    snapshot: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Timestamptz, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    valid_from: ::autumn_web::time::Timestamp,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Timestamptz, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    recorded_at: ::autumn_web::time::Timestamp,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    prev_hash: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    hash: ::std::string::String,
                                }

                                let raw_rows: ::std::vec::Vec<__AutumnLedgerRow> =
                                    ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT id, table_name, tenant_id, record_id, seq, op, actor, \
                                         request_id, snapshot, valid_from, \
                                         recorded_at, prev_hash, hash \
                                         FROM _autumn_ledger_revisions \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3::text IS NULL OR tenant_id = $3) \
                                         ORDER BY seq ASC, id ASC"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(#table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__ledger_tenant_id)
                                    .get_results::<__AutumnLedgerRow>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;

                                #ledger_map_rows
                            }},
                            sqlite => {{
                                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                                struct __AutumnLedgerRow {
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    table_name: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    tenant_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    record_id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    seq: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    op: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    actor: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    request_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    snapshot: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    valid_from: ::autumn_web::time::Timestamp,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    recorded_at: ::autumn_web::time::Timestamp,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    prev_hash: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    hash: ::std::string::String,
                                }

                                let raw_rows: ::std::vec::Vec<__AutumnLedgerRow> =
                                    ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT id, table_name, tenant_id, record_id, seq, op, actor, \
                                         request_id, snapshot, valid_from, \
                                         recorded_at, prev_hash, hash \
                                         FROM _autumn_ledger_revisions \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3 IS NULL OR tenant_id = $3) \
                                         ORDER BY seq ASC, id ASC"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(#table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__ledger_tenant_id)
                                    .get_results::<__AutumnLedgerRow>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;

                                #ledger_map_rows
                            }},
                        };

                    ::core::result::Result::Ok(revisions)
                }

                /// One page of the record's revision chain, oldest first (#2319).
                ///
                /// A keyset page on `(seq, id)`. Each page is one indexed read,
                /// so chain length does not change its cost. Pass the returned
                /// `next` cursor to read the next page. Pages are separate
                /// reads, not one snapshot: a write between two pages can add
                /// revisions to a later page.
                ///
                /// # Errors
                ///
                /// The same as [`ledger_revisions`](Self::ledger_revisions).
                pub async fn ledger_revisions_page(
                    &self,
                    record_id: i64,
                    page: ::autumn_web::ledger::LedgerPageRequest,
                ) -> ::autumn_web::AutumnResult<::autumn_web::ledger::LedgerRevisionPage> {
                    #ledger_cross_shard_guard
                    #ledger_cross_tenant_guard
                    #ledger_tenant_setup

                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    ::autumn_web::ledger::read_revisions_page(
                        &mut *conn,
                        #table_name,
                        __ledger_tenant_id,
                        record_id,
                        page,
                    )
                    .await
                }

                /// The single revision in force at a bitemporal instant,
                /// fetched directly rather than through
                /// [`ledger_revisions`](Self::ledger_revisions).
                ///
                /// `ledger_revisions` reads every stored revision — and every
                /// stored snapshot, the largest column in the table — to
                /// answer a question that has exactly one answer. This issues
                /// one indexed, bounded lookup instead: `ORDER BY seq DESC
                /// LIMIT 1` against `idx_autumn_ledger_revisions_record`,
                /// with the same `None`-is-unbounded predicate
                /// [`snapshot_as_of`](crate::ledger::snapshot_as_of) applies
                /// in memory, now evaluated by the database. Picking the
                /// greatest surviving `seq` via `ORDER BY ... LIMIT 1` is
                /// `max_by_key(seq)` over the qualifying rows — the same
                /// selection, computed the same way, just without
                /// materializing the rows that lose.
                ///
                /// `recorded_at` is monotonic non-decreasing in `seq` (see
                /// [`monotonic_recorded_at`](crate::ledger::monotonic_recorded_at)),
                /// so a transaction-time bound — what
                /// [`ledger_as_of`](Self::ledger_as_of) and
                /// [`ledger_diff`](Self::ledger_diff) use — lets the scan
                /// stop at the first qualifying row: only the revisions newer
                /// than the answer are read, never the whole chain. A
                /// valid-time bound alone has no such guarantee (a
                /// back-dated correction can land anywhere in `seq` order),
                /// so it can still read back to the front of the chain in the
                /// worst case — exactly what `ledger_revisions` always did,
                /// never worse.
                ///
                /// # Errors
                ///
                /// Returns an error if the ledger table cannot be read, or if
                /// the matching revision's stored snapshot is no longer valid
                /// JSON.
                #[doc(hidden)]
                async fn __autumn_ledger_revision_at(
                    &self,
                    record_id: i64,
                    as_of: ::autumn_web::ledger::LedgerAsOf,
                ) -> ::autumn_web::AutumnResult<::core::option::Option<::autumn_web::ledger::LedgerRevision>> {
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl as _;

                    #ledger_cross_shard_guard
                    #ledger_cross_tenant_guard
                    #ledger_tenant_setup

                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let __ledger_transaction_bound = as_of.transaction;
                    let __ledger_valid_bound = as_of.valid;

                    let revision: ::core::option::Option<::autumn_web::ledger::LedgerRevision> =
                        ::autumn_web::backend_select! {
                            pg => {{
                                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                                struct __AutumnLedgerRow {
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    table_name: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    tenant_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    record_id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    seq: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    op: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    actor: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    request_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    snapshot: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Timestamptz, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    valid_from: ::autumn_web::time::Timestamp,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Timestamptz, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    recorded_at: ::autumn_web::time::Timestamp,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    prev_hash: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    hash: ::std::string::String,
                                }

                                let raw_row: ::core::option::Option<__AutumnLedgerRow> =
                                    ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT id, table_name, tenant_id, record_id, seq, op, actor, \
                                         request_id, snapshot, valid_from, \
                                         recorded_at, prev_hash, hash \
                                         FROM _autumn_ledger_revisions \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3::text IS NULL OR tenant_id = $3) \
                                         AND ($4::timestamptz IS NULL OR recorded_at <= $4) \
                                         AND ($5::timestamptz IS NULL OR valid_from <= $5) \
                                         ORDER BY seq DESC LIMIT 1"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(#table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__ledger_tenant_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_transaction_bound))
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_valid_bound))
                                    .get_results::<__AutumnLedgerRow>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?
                                    .into_iter()
                                    .next();

                                #ledger_map_row_opt
                            }},
                            sqlite => {{
                                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                                struct __AutumnLedgerRow {
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    table_name: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    tenant_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    record_id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    seq: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    op: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    actor: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    request_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    snapshot: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    valid_from: ::autumn_web::time::Timestamp,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    recorded_at: ::autumn_web::time::Timestamp,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    prev_hash: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    hash: ::std::string::String,
                                }

                                let raw_row: ::core::option::Option<__AutumnLedgerRow> =
                                    ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT id, table_name, tenant_id, record_id, seq, op, actor, \
                                         request_id, snapshot, valid_from, \
                                         recorded_at, prev_hash, hash \
                                         FROM _autumn_ledger_revisions \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3 IS NULL OR tenant_id = $3) \
                                         AND ($4 IS NULL OR recorded_at <= $4) \
                                         AND ($5 IS NULL OR valid_from <= $5) \
                                         ORDER BY seq DESC LIMIT 1"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(#table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__ledger_tenant_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_transaction_bound))
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_valid_bound))
                                    .get_results::<__AutumnLedgerRow>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?
                                    .into_iter()
                                    .next();

                                #ledger_map_row_opt
                            }},
                        };

                    ::core::result::Result::Ok(revision)
                }

                /// Both endpoints of a [`ledger_diff_at`](Self::ledger_diff_at)
                /// window, resolved from **one statement** on **one
                /// connection**.
                ///
                /// Two independent calls to
                /// [`__autumn_ledger_revision_at`](Self::__autumn_ledger_revision_at)
                /// — one per endpoint — would each take their own snapshot: a
                /// write landing between them (or, on a routed read replica,
                /// replica lag advancing between them) could resolve `from`
                /// and `to` against two different database states, reporting
                /// a phantom change on an unchanged window or missing one
                /// that happened. The single full-chain `ledger_revisions`
                /// read this replaced never had that problem — one read, one
                /// snapshot, both endpoints computed from it in memory — so
                /// this restores the same guarantee: a `UNION ALL` of the two
                /// bounded lookups is one SQL command, and Postgres assigns
                /// one snapshot per top-level command (even under `READ
                /// COMMITTED`), so both arms see the identical database
                /// state. Each arm keeps its own `ORDER BY seq DESC LIMIT 1`,
                /// so the bounded-scan property
                /// [`__autumn_ledger_revision_at`](Self::__autumn_ledger_revision_at)
                /// exists for is unaffected — this is strictly one statement
                /// where the naive two-call version was two.
                ///
                /// # Errors
                ///
                /// Returns an error if the ledger table cannot be read, or if
                /// a matching revision's stored snapshot is no longer valid
                /// JSON.
                #[doc(hidden)]
                async fn __autumn_ledger_diff_revisions_at(
                    &self,
                    record_id: i64,
                    from: ::autumn_web::ledger::LedgerAsOf,
                    to: ::autumn_web::ledger::LedgerAsOf,
                ) -> ::autumn_web::AutumnResult<(
                    ::core::option::Option<::autumn_web::ledger::LedgerRevision>,
                    ::core::option::Option<::autumn_web::ledger::LedgerRevision>,
                )> {
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl as _;

                    #ledger_cross_shard_guard
                    #ledger_cross_tenant_guard
                    #ledger_tenant_setup

                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let __ledger_from_transaction_bound = from.transaction;
                    let __ledger_from_valid_bound = from.valid;
                    let __ledger_to_transaction_bound = to.transaction;
                    let __ledger_to_valid_bound = to.valid;

                    let (from_revision, to_revision): (
                        ::core::option::Option<::autumn_web::ledger::LedgerRevision>,
                        ::core::option::Option<::autumn_web::ledger::LedgerRevision>,
                    ) = ::autumn_web::backend_select! {
                        pg => {{
                            #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                            struct __AutumnLedgerDiffRow {
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                which: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                id: i64,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                table_name: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                tenant_id: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                record_id: i64,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                seq: i64,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                op: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                actor: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                request_id: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                snapshot: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Timestamptz, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                valid_from: ::autumn_web::time::Timestamp,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Timestamptz, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                recorded_at: ::autumn_web::time::Timestamp,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                prev_hash: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                hash: ::std::string::String,
                            }

                            let raw_rows: ::std::vec::Vec<__AutumnLedgerDiffRow> =
                                ::autumn_web::reexports::diesel::sql_query(
                                    "SELECT * FROM ( \
                                     SELECT 'from' AS which, id, table_name, tenant_id, record_id, seq, op, actor, \
                                     request_id, snapshot, valid_from, recorded_at, prev_hash, hash \
                                     FROM _autumn_ledger_revisions \
                                     WHERE table_name = $1 AND record_id = $2 \
                                     AND ($3::text IS NULL OR tenant_id = $3) \
                                     AND ($4::timestamptz IS NULL OR recorded_at <= $4) \
                                     AND ($5::timestamptz IS NULL OR valid_from <= $5) \
                                     ORDER BY seq DESC LIMIT 1 \
                                     ) AS __from_rev \
                                     UNION ALL \
                                     SELECT * FROM ( \
                                     SELECT 'to' AS which, id, table_name, tenant_id, record_id, seq, op, actor, \
                                     request_id, snapshot, valid_from, recorded_at, prev_hash, hash \
                                     FROM _autumn_ledger_revisions \
                                     WHERE table_name = $1 AND record_id = $2 \
                                     AND ($3::text IS NULL OR tenant_id = $3) \
                                     AND ($6::timestamptz IS NULL OR recorded_at <= $6) \
                                     AND ($7::timestamptz IS NULL OR valid_from <= $7) \
                                     ORDER BY seq DESC LIMIT 1 \
                                     ) AS __to_rev"
                                )
                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(#table_name)
                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__ledger_tenant_id)
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_from_transaction_bound))
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_from_valid_bound))
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_to_transaction_bound))
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_to_valid_bound))
                                .get_results::<__AutumnLedgerDiffRow>(&mut conn)
                                .await
                                .map_err(::autumn_web::AutumnError::from)?;

                            #ledger_map_diff_rows
                        }},
                        sqlite => {{
                            #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                            struct __AutumnLedgerDiffRow {
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                which: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                id: i64,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                table_name: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                tenant_id: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                record_id: i64,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                seq: i64,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                op: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                actor: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                request_id: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                snapshot: ::std::string::String,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                valid_from: ::autumn_web::time::Timestamp,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                recorded_at: ::autumn_web::time::Timestamp,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                prev_hash: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                hash: ::std::string::String,
                            }

                            let raw_rows: ::std::vec::Vec<__AutumnLedgerDiffRow> =
                                ::autumn_web::reexports::diesel::sql_query(
                                    "SELECT * FROM ( \
                                     SELECT 'from' AS which, id, table_name, tenant_id, record_id, seq, op, actor, \
                                     request_id, snapshot, valid_from, recorded_at, prev_hash, hash \
                                     FROM _autumn_ledger_revisions \
                                     WHERE table_name = $1 AND record_id = $2 \
                                     AND ($3 IS NULL OR tenant_id = $3) \
                                     AND ($4 IS NULL OR recorded_at <= $4) \
                                     AND ($5 IS NULL OR valid_from <= $5) \
                                     ORDER BY seq DESC LIMIT 1 \
                                     ) AS __from_rev \
                                     UNION ALL \
                                     SELECT * FROM ( \
                                     SELECT 'to' AS which, id, table_name, tenant_id, record_id, seq, op, actor, \
                                     request_id, snapshot, valid_from, recorded_at, prev_hash, hash \
                                     FROM _autumn_ledger_revisions \
                                     WHERE table_name = $1 AND record_id = $2 \
                                     AND ($3 IS NULL OR tenant_id = $3) \
                                     AND ($6 IS NULL OR recorded_at <= $6) \
                                     AND ($7 IS NULL OR valid_from <= $7) \
                                     ORDER BY seq DESC LIMIT 1 \
                                     ) AS __to_rev"
                                )
                                .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(#table_name)
                                .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__ledger_tenant_id)
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_from_transaction_bound))
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_from_valid_bound))
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_to_transaction_bound))
                                .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(__ledger_to_valid_bound))
                                .get_results::<__AutumnLedgerDiffRow>(&mut conn)
                                .await
                                .map_err(::autumn_web::AutumnError::from)?;

                            #ledger_map_diff_rows
                        }},
                    };

                    ::core::result::Result::Ok((from_revision, to_revision))
                }

                /// The record's exact state at a past **transaction** instant —
                /// what a plain query would have returned at that moment.
                ///
                /// Returns `None` when the record did not exist yet. A ledgered
                /// entity is `soft_delete`, so a deleted record still resolves:
                /// the reconstructed model carries the `deleted_at` a live query
                /// would have shown, and live-only callers check it exactly as
                /// they would against the table.
                ///
                /// # Errors
                ///
                /// Propagates read errors from
                /// [`ledger_revisions`](Self::ledger_revisions), and fails if a
                /// snapshot cannot be deserialized back into the model.
                pub async fn ledger_as_of(
                    &self,
                    record_id: i64,
                    at: ::autumn_web::time::Timestamp,
                ) -> ::autumn_web::AutumnResult<::core::option::Option<#model_name>> {
                    self.ledger_as_of_at(record_id, ::autumn_web::ledger::LedgerAsOf::transaction(at)).await
                }

                /// The record's exact state at a bitemporal instant.
                ///
                /// See [`LedgerAsOf`](::autumn_web::ledger::LedgerAsOf) for how
                /// the transaction-time and valid-time bounds combine.
                ///
                /// # Errors
                ///
                /// Propagates read errors from
                /// [`__autumn_ledger_revision_at`](Self::__autumn_ledger_revision_at),
                /// and fails if a snapshot cannot be deserialized back into
                /// the model.
                pub async fn ledger_as_of_at(
                    &self,
                    record_id: i64,
                    as_of: ::autumn_web::ledger::LedgerAsOf,
                ) -> ::autumn_web::AutumnResult<::core::option::Option<#model_name>> {
                    let ::core::option::Option::Some(revision) =
                        self.__autumn_ledger_revision_at(record_id, as_of).await?
                    else {
                        return ::core::result::Result::Ok(::core::option::Option::None);
                    };
                    let model = Self::__autumn_ledger_model_from_snapshot(record_id, &revision)?;
                    ::core::result::Result::Ok(::core::option::Option::Some(model))
                }

                /// The field-level delta of one record between two transaction
                /// instants.
                ///
                /// Columns that were added or removed between the two instants
                /// are reported alongside changed ones. A record that did not
                /// exist at `from` reports every column as added.
                ///
                /// # Errors
                ///
                /// Propagates read errors from
                /// [`ledger_revisions`](Self::ledger_revisions).
                pub async fn ledger_diff(
                    &self,
                    record_id: i64,
                    from: ::autumn_web::time::Timestamp,
                    to: ::autumn_web::time::Timestamp,
                ) -> ::autumn_web::AutumnResult<::autumn_web::ledger::LedgerDiff> {
                    self.ledger_diff_at(
                        record_id,
                        ::autumn_web::ledger::LedgerAsOf::transaction(from),
                        ::autumn_web::ledger::LedgerAsOf::transaction(to),
                    )
                    .await
                }

                /// The field-level delta of one record between two bitemporal
                /// instants.
                ///
                /// # Errors
                ///
                /// Propagates read errors from
                /// [`__autumn_ledger_diff_revisions_at`](Self::__autumn_ledger_diff_revisions_at).
                pub async fn ledger_diff_at(
                    &self,
                    record_id: i64,
                    from: ::autumn_web::ledger::LedgerAsOf,
                    to: ::autumn_web::ledger::LedgerAsOf,
                ) -> ::autumn_web::AutumnResult<::autumn_web::ledger::LedgerDiff> {
                    let (from_rev, to_rev) =
                        self.__autumn_ledger_diff_revisions_at(record_id, from, to).await?;
                    let from_seq = from_rev.as_ref().map(|r| r.seq);
                    let to_seq = to_rev.as_ref().map(|r| r.seq);
                    // Diffing stored snapshots directly would compare the
                    // ciphertext of `#[encrypted]` columns, which carries a fresh
                    // nonce per write and so always differs even when the
                    // plaintext did not. Reconstruct each side and diff the
                    // model's own view instead.
                    let empty = ::autumn_web::reexports::serde_json::Value::Object(
                        ::autumn_web::reexports::serde_json::Map::new(),
                    );
                    let before = match &from_rev {
                        ::core::option::Option::None => empty.clone(),
                        ::core::option::Option::Some(revision) =>
                            Self::__autumn_ledger_view_of(record_id, revision)?,
                    };
                    let after = match &to_rev {
                        ::core::option::Option::None => empty,
                        ::core::option::Option::Some(revision) =>
                            Self::__autumn_ledger_view_of(record_id, revision)?,
                    };
                    ::core::result::Result::Ok(::autumn_web::ledger::LedgerDiff {
                        record_id,
                        from_seq,
                        to_seq,
                        changes: ::autumn_web::ledger::diff_snapshots(&before, &after),
                    })
                }

                /// Reconstruct the model a revision describes.
                #[doc(hidden)]
                fn __autumn_ledger_model_from_snapshot(
                    record_id: i64,
                    revision: &::autumn_web::ledger::LedgerRevision,
                ) -> ::autumn_web::AutumnResult<#model_name> {
                    // #2326: bring an older snapshot to the current shape first.
                    let (snapshot, stored) = Self::__autumn_ledger_upcast(record_id, revision)?;
                    // #2326: the codec leaves an undecryptable envelope in place. Refuse it here.
                    ::autumn_web::ledger::ensure_snapshot_recoverable(
                        #table_name,
                        record_id,
                        revision.seq,
                        &snapshot,
                    )?;
                    #model_name::__autumn_commit_hook_from_value(snapshot)
                        .map_err(|err| ::autumn_web::ledger::schema_mismatch_at(
                            #table_name,
                            record_id,
                            revision.seq,
                            stored,
                            <#model_name as ::autumn_web::ledger::LedgeredRecord>::LEDGER_SCHEMA_VERSION,
                            &format!("cannot decode into {}: {err}", stringify!(#model_name)),
                        ))
                }

                /// A revision's snapshot in the current model shape, with the
                /// version it was written at (#2326).
                #[doc(hidden)]
                fn __autumn_ledger_upcast(
                    record_id: i64,
                    revision: &::autumn_web::ledger::LedgerRevision,
                ) -> ::autumn_web::AutumnResult<(
                    ::autumn_web::reexports::serde_json::Value,
                    u32,
                )> {
                    ::autumn_web::ledger::upcast_snapshot(
                        #table_name,
                        record_id,
                        revision.seq,
                        &revision.snapshot,
                        <#model_name as ::autumn_web::ledger::LedgeredRecord>::LEDGER_SCHEMA_VERSION,
                        <#model_name as ::autumn_web::ledger::LedgeredRecord>::ledger_upcast,
                    )
                }

                /// A revision's model, in the same public projection
                /// `__autumn_ledger_live_view` produces for the live row — so a
                /// diff and the live-state cross-check compare like with like.
                #[doc(hidden)]
                fn __autumn_ledger_view_of(
                    record_id: i64,
                    revision: &::autumn_web::ledger::LedgerRevision,
                ) -> ::autumn_web::AutumnResult<::autumn_web::reexports::serde_json::Value> {
                    let model = Self::__autumn_ledger_model_from_snapshot(record_id, revision)?;
                    ::core::result::Result::Ok(
                        ::autumn_web::reexports::serde_json::to_value(&model).unwrap_or(
                            ::autumn_web::reexports::serde_json::Value::Object(
                                ::autumn_web::reexports::serde_json::Map::new(),
                            ),
                        ),
                    )
                }

                /// Verify that the record's stored history was never rewritten.
                ///
                /// Detects mutation, insertion, deletion and re-linking of stored
                /// revisions and reports the first broken link. An intact report
                /// carries the head hash — pin it outside the database to detect
                /// a wholesale chain rewrite too.
                ///
                /// # Errors
                ///
                /// Propagates read errors from
                /// [`ledger_revisions_page`](Self::ledger_revisions_page).
                pub async fn ledger_verify(
                    &self,
                    record_id: i64,
                ) -> ::autumn_web::AutumnResult<::autumn_web::ledger::LedgerVerification> {
                    // The chain alone cannot see a truncated tail — lopping the
                    // last revisions off leaves something internally perfect — nor
                    // a write that reached the table without appending a revision.
                    // Cross-checking the head against the live row closes both.
                    //
                    // Both reads are taken twice: a write landing between them
                    // would look exactly like a divergence, and this routine
                    // exists to produce trustworthy accusations. If the chain head
                    // moved under us, the live comparison is skipped rather than
                    // reported — a concurrent write is not tampering.
                    // #2319: read the chain in pages. Memory holds one page
                    // and the head, however long the chain is.
                    let mut verifier = ::autumn_web::ledger::LedgerChainVerifier::new(record_id);
                    let mut last: ::core::option::Option<::autumn_web::ledger::LedgerRevision> =
                        ::core::option::Option::None;
                    let __verify_limit = ::autumn_web::ledger::LedgerPageRequest::VERIFY_LIMIT;
                    let mut request = ::autumn_web::ledger::LedgerPageRequest::first(__verify_limit);
                    loop {
                        // #2326: a non-canonical snapshot is a break, not an error.
                        let page = match self.ledger_revisions_page(record_id, request).await {
                            ::core::result::Result::Ok(page) => page,
                            ::core::result::Result::Err(err) =>
                                return ::autumn_web::ledger::verification_from_read_error(record_id, err),
                        };
                        let next = page.next_request(__verify_limit);
                        let mut revisions = page.revisions;
                        for revision in &revisions {
                            verifier.push(revision);
                        }
                        if let ::core::option::Option::Some(revision) = revisions.pop() {
                            last = ::core::option::Option::Some(revision);
                        }
                        match next {
                            ::core::option::Option::Some(next) => request = next,
                            ::core::option::Option::None => break,
                        }
                    }
                    let live = self.__autumn_ledger_live_view(record_id).await?;
                    // Head and mark in ONE statement: read separately they could
                    // come from differently-lagged replicas, and a fresh mark
                    // against a stale head is indistinguishable from a truncated
                    // tail. This routine exists to produce trustworthy
                    // accusations, so it does not manufacture that one.
                    let ::autumn_web::ledger::LedgerPin {
                        head: settled_head,
                        high_water,
                    } = self.__autumn_ledger_settled_state(record_id).await?;
                    let stable = settled_head.as_ref().map(|h| h.seq)
                        == last.as_ref().map(|r| r.seq);

                    let live_state = if stable {
                        match (last.as_ref(), live.as_ref()) {
                            (_, ::core::option::Option::None) =>
                                ::autumn_web::ledger::LedgerLiveState::Absent,
                            (::core::option::Option::None, ::core::option::Option::Some(_)) =>
                                ::autumn_web::ledger::LedgerLiveState::Diverged,
                            (
                                ::core::option::Option::Some(head),
                                ::core::option::Option::Some(live_value),
                            ) => {
                                // Both sides are codec-shaped: the stored snapshot
                                // already is, and the live row was re-encoded
                                // through the same codec. Decrypted before
                                // comparison — see the helper.
                                // #2326: the head may predate a schema change. Bring it to
                                // the current shape. When that fails, skip the live check.
                                // A schema error is not tamper evidence.
                                match Self::__autumn_ledger_upcast(record_id, head) {
                                    ::core::result::Result::Ok((snapshot, stored)) => {
                                        // Only a head from an older schema version may
                                        // lack a column. A head at the current version
                                        // is compared strictly.
                                        let older = stored
                                            < <#model_name as ::autumn_web::ledger::LedgeredRecord>::LEDGER_SCHEMA_VERSION;
                                        if Self::__autumn_ledger_live_matches(&snapshot, live_value, older) {
                                            ::autumn_web::ledger::LedgerLiveState::Matches
                                        } else {
                                            ::autumn_web::ledger::LedgerLiveState::Diverged
                                        }
                                    }
                                    ::core::result::Result::Err(err) => {
                                        ::autumn_web::ledger::note_live_check_skipped(
                                            #table_name,
                                            record_id,
                                            &err,
                                        );
                                        ::autumn_web::ledger::LedgerLiveState::NotChecked
                                    }
                                }
                            }
                        }
                    } else {
                        ::autumn_web::ledger::LedgerLiveState::NotChecked
                    };

                    // #2323: the high-water mark is read under the same
                    // stability gate as the live row. It is not authoritative —
                    // `verify_chain_with_high_water` reports the two
                    // disagreeing in either direction — but a mark read while a
                    // write was landing would look exactly like a truncation, so
                    // a moving head skips it rather than accusing.
                    let high_water_state = if stable {
                        match high_water.as_ref() {
                            ::core::option::Option::Some(mark) =>
                                ::autumn_web::ledger::LedgerHighWaterState::Present(mark),
                            ::core::option::Option::None =>
                                ::autumn_web::ledger::LedgerHighWaterState::Absent,
                        }
                    } else {
                        ::autumn_web::ledger::LedgerHighWaterState::NotChecked
                    };

                    ::core::result::Result::Ok(verifier.finish(live_state, high_water_state))
                }

                /// Whether the head revision describes the row the table holds.
                ///
                /// Both sides are the model's durable per-field codec output —
                /// which carries `#[private]` and `#[encrypted]` columns that the
                /// model's public JSON omits — decrypted before comparison.
                ///
                /// Decryption is what makes this comparison meaningful. Raw
                /// ciphertext is never comparable between a stored snapshot and a
                /// freshly encoded live row (randomized mode draws a fresh nonce
                /// per write; deterministic mode is stable only while the key is),
                /// but the plaintext underneath is — so a revision whose only
                /// change was to an encrypted column is still visible here, and a
                /// key rotation is not mistaken for tampering: each envelope
                /// carries the `key_id` that encrypted it, so a retired key still
                /// decrypts.
                ///
                /// `tolerate_new_columns` is set only for a head written under an older
                /// schema version. See `autumn_web::ledger::snapshots_agree`.
                ///
                /// A column whose key is gone entirely cannot be compared at all;
                /// it is dropped from **both** sides rather than read as a
                /// divergence. Only that residue is invisible to the cross-check,
                /// and the revision hash still covers it.
                #[doc(hidden)]
                fn __autumn_ledger_live_matches(
                    head: &::autumn_web::reexports::serde_json::Value,
                    live: &::autumn_web::reexports::serde_json::Value,
                    tolerate_new_columns: bool,
                ) -> bool {
                    let mut head = head.clone();
                    let mut live = live.clone();
                    let mut unrecoverable =
                        ::autumn_web::encryption::decrypt_snapshot_columns(#table_name, &mut head);
                    unrecoverable.extend(
                        ::autumn_web::encryption::decrypt_snapshot_columns(#table_name, &mut live),
                    );
                    for column in unrecoverable {
                        if let ::core::option::Option::Some(object) = head.as_object_mut() {
                            object.remove(column);
                        }
                        if let ::core::option::Option::Some(object) = live.as_object_mut() {
                            object.remove(column);
                        }
                    }
                    // #2326: a head from an older schema may lack a new column.
                    ::autumn_web::ledger::snapshots_agree(&head, &live, tolerate_new_columns)
                }

                /// The live row encoded through the model's durable codec, or
                /// `None` when the record has no row at all.
                ///
                /// Reads with soft-deleted rows included: a ledgered delete leaves
                /// the row in place, so "absent" here means erased out of band.
                /// See [`__autumn_ledger_live_matches`](Self::__autumn_ledger_live_matches)
                /// for how it is compared against a stored snapshot.
                #[doc(hidden)]
                async fn __autumn_ledger_live_view(
                    &self,
                    record_id: i64,
                ) -> ::autumn_web::AutumnResult<::core::option::Option<::autumn_web::reexports::serde_json::Value>> {
                    use ::autumn_web::reexports::diesel::prelude::*;
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;

                    #ledger_cross_shard_guard
                    #ledger_cross_tenant_guard
                    #ledger_tenant_setup

                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let row: ::core::option::Option<#model_name> = #ledger_live_row_query
                        .optional()
                        .map_err(::autumn_web::AutumnError::from)?;

                    match row {
                        ::core::option::Option::None =>
                            ::core::result::Result::Ok(::core::option::Option::None),
                        ::core::option::Option::Some(model) => {
                            ::core::result::Result::Ok(::core::option::Option::Some(
                                model.__autumn_commit_hook_to_value()?,
                            ))
                        }
                    }
                }

                /// The record's chain head and high-water mark, read in one
                /// statement on one connection (issue #2323).
                ///
                /// One statement on purpose. `ledger_verify` cross-checks the
                /// two against each other, and a mark read from a *different*
                /// connection than the head can come from a differently-lagged
                /// replica — which would look exactly like a truncated tail
                /// (`MissingRevision`) or a rolled-back mark
                /// (`HighWaterBehind`) on a chain nobody touched. Reading both
                /// from one snapshot makes that class of false accusation
                /// impossible rather than unlikely.
                ///
                /// The `(SELECT 1)` anchor is what keeps the row coming back
                /// when neither side has anything, so "no head" and "no mark"
                /// are distinguishable from "no row".
                ///
                /// # Errors
                ///
                /// Returns an error if either table cannot be read.
                #[doc(hidden)]
                pub async fn __autumn_ledger_settled_state(
                    &self,
                    record_id: i64,
                ) -> ::autumn_web::AutumnResult<::autumn_web::ledger::LedgerPin> {
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl as _;

                    // Two indexed single-row lookups. Pinning a head is something an
                    // operator polls on a schedule, so it must not cost a scan and a
                    // JSON parse of every revision the record ever had.
                    //
                    // The two tenant predicates are spelled differently on purpose.
                    // The head leg keeps `($3 IS NULL OR tenant_id = $3)`,
                    // byte-for-byte what `ledger_revisions` uses, so the head this
                    // returns is always the head of the chain that routine walks. The
                    // mark leg uses `COALESCE($3, '')`, the key the append writes and
                    // the migration backfills, because `tenant_key` is NOT NULL. They
                    // agree for every reachable configuration:
                    // `ledger_cross_tenant_guard` above rejects `across_tenants`, so a
                    // tenant-scoped repository always binds `Some`, and an unscoped
                    // one always wrote `tenant_id IS NULL` / `tenant_key = ''`.
                    #ledger_cross_shard_guard
                    #ledger_cross_tenant_guard
                    #ledger_tenant_setup

                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    let settled = ::autumn_web::backend_select! {
                        pg => {{
                            #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                            struct __AutumnLedgerSettled {
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::BigInt>)]
                                head_seq: ::core::option::Option<i64>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                head_hash: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, deserialize_as = ::autumn_web::db::SqlNullableTimestamp)]
                                head_recorded_at: ::core::option::Option<::autumn_web::time::Timestamp>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::BigInt>)]
                                mark_seq: ::core::option::Option<i64>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                mark_hash: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, deserialize_as = ::autumn_web::db::SqlNullableTimestamp)]
                                mark_recorded_at: ::core::option::Option<::autumn_web::time::Timestamp>,
                            }
                            ::autumn_web::reexports::diesel::sql_query(
                                "SELECT __head.seq AS head_seq, \
                                        __head.hash AS head_hash, \
                                        __head.recorded_at AS head_recorded_at, \
                                        __mark.high_seq AS mark_seq, \
                                        __mark.head_hash AS mark_hash, \
                                        __mark.recorded_at AS mark_recorded_at \
                                 FROM (SELECT 1 AS anchor) AS __anchor \
                                 LEFT JOIN ( \
                                     SELECT seq, hash, recorded_at FROM _autumn_ledger_revisions \
                                     WHERE table_name = $1 AND record_id = $2 \
                                     AND ($3::text IS NULL OR tenant_id = $3) \
                                     ORDER BY seq DESC LIMIT 1 \
                                 ) AS __head ON 1 = 1 \
                                 LEFT JOIN _autumn_ledger_high_water AS __mark \
                                 ON __mark.table_name = $1 AND __mark.record_id = $2 \
                                 AND __mark.tenant_key = COALESCE($3::text, '')"
                            )
                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(#table_name)
                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                            .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__ledger_tenant_id)
                            .get_results::<__AutumnLedgerSettled>(&mut conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?
                            .into_iter()
                            .next()
                            .map(|row| ::autumn_web::ledger::LedgerPin {
                                head: row.head_seq.zip(row.head_hash).zip(row.head_recorded_at).map(
                                    |((seq, hash), recorded_at)| ::autumn_web::ledger::LedgerHead {
                                        record_id, seq, hash, recorded_at,
                                    },
                                ),
                                high_water: row.mark_seq.zip(row.mark_hash).zip(row.mark_recorded_at).map(
                                    |((seq, hash), recorded_at)| ::autumn_web::ledger::LedgerHighWater {
                                        record_id, seq, hash, recorded_at,
                                    },
                                ),
                            })
                        }},
                        sqlite => {{
                            #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                            struct __AutumnLedgerSettled {
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::BigInt>)]
                                head_seq: ::core::option::Option<i64>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                head_hash: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, deserialize_as = ::autumn_web::db::SqlNullableTimestamp)]
                                head_recorded_at: ::core::option::Option<::autumn_web::time::Timestamp>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::BigInt>)]
                                mark_seq: ::core::option::Option<i64>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                mark_hash: ::core::option::Option<::std::string::String>,
                                #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, deserialize_as = ::autumn_web::db::SqlNullableTimestamp)]
                                mark_recorded_at: ::core::option::Option<::autumn_web::time::Timestamp>,
                            }
                            ::autumn_web::reexports::diesel::sql_query(
                                "SELECT __head.seq AS head_seq, \
                                        __head.hash AS head_hash, \
                                        __head.recorded_at AS head_recorded_at, \
                                        __mark.high_seq AS mark_seq, \
                                        __mark.head_hash AS mark_hash, \
                                        __mark.recorded_at AS mark_recorded_at \
                                 FROM (SELECT 1 AS anchor) AS __anchor \
                                 LEFT JOIN ( \
                                     SELECT seq, hash, recorded_at FROM _autumn_ledger_revisions \
                                     WHERE table_name = $1 AND record_id = $2 \
                                     AND ($3 IS NULL OR tenant_id = $3) \
                                     ORDER BY seq DESC LIMIT 1 \
                                 ) AS __head ON 1 = 1 \
                                 LEFT JOIN _autumn_ledger_high_water AS __mark \
                                 ON __mark.table_name = $1 AND __mark.record_id = $2 \
                                 AND __mark.tenant_key = COALESCE($3, '')"
                            )
                            .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(#table_name)
                            .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                            .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__ledger_tenant_id)
                            .get_results::<__AutumnLedgerSettled>(&mut conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?
                            .into_iter()
                            .next()
                            .map(|row| ::autumn_web::ledger::LedgerPin {
                                head: row.head_seq.zip(row.head_hash).zip(row.head_recorded_at).map(
                                    |((seq, hash), recorded_at)| ::autumn_web::ledger::LedgerHead {
                                        record_id, seq, hash, recorded_at,
                                    },
                                ),
                                high_water: row.mark_seq.zip(row.mark_hash).zip(row.mark_recorded_at).map(
                                    |((seq, hash), recorded_at)| ::autumn_web::ledger::LedgerHighWater {
                                        record_id, seq, hash, recorded_at,
                                    },
                                ),
                            })
                        }},
                    };
                    ::core::result::Result::Ok(settled.unwrap_or(
                        ::autumn_web::ledger::LedgerPin {
                            head: ::core::option::Option::None,
                            high_water: ::core::option::Option::None,
                        },
                    ))
                }

                /// The record's chain head and high-water mark, from **one**
                /// statement and one snapshot — what an audit posture pins
                /// outside the database (issue #2323).
                ///
                /// Prefer this over calling
                /// [`ledger_head`](Self::ledger_head) and
                /// [`ledger_high_water`](Self::ledger_high_water) in
                /// sequence. Those take a snapshot each, so an ordinary append
                /// landing between them hands you a head at sequence `N`
                /// beside a mark at `N+1` — which reads exactly like the
                /// truncation the mark exists to expose. The two are only
                /// meaningful as a pair; read them as one.
                ///
                /// # Errors
                ///
                /// Returns an error if either ledger table cannot be read.
                pub async fn ledger_pin(
                    &self,
                    record_id: i64,
                ) -> ::autumn_web::AutumnResult<::autumn_web::ledger::LedgerPin> {
                    self.__autumn_ledger_settled_state(record_id).await
                }

                /// The head of the record's chain, for pinning outside the
                /// database.
                ///
                /// Returns `None` for a record with no revisions. The head is
                /// reported whether or not the chain verifies — pair it with
                /// [`ledger_verify`](Self::ledger_verify) when you need both.
                ///
                /// # Errors
                ///
                /// Propagates read errors from
                /// [`ledger_revisions`](Self::ledger_revisions).
                pub async fn ledger_head(
                    &self,
                    record_id: i64,
                ) -> ::autumn_web::AutumnResult<::core::option::Option<::autumn_web::ledger::LedgerHead>> {
                    ::core::result::Result::Ok(
                        self.__autumn_ledger_settled_state(record_id).await?.head,
                    )
                }

                /// The record's out-of-band high-water mark (issue #2323).
                ///
                /// The highest sequence number the record's chain has ever
                /// reached, kept in `_autumn_ledger_high_water` rather than
                /// among the revisions themselves — so deleting the newest
                /// revision no longer lets an ordinary write re-use its
                /// sequence number.
                ///
                /// Returns `None` for a record that has no mark: one that was
                /// never written, or whose mark row was removed.
                /// [`ledger_verify`](Self::ledger_verify) is what turns the
                /// second case into an accusation — a mark on its own proves
                /// nothing, and this method deliberately does not judge.
                ///
                /// # Errors
                ///
                /// Returns an error if the mark table cannot be read.
                pub async fn ledger_high_water(
                    &self,
                    record_id: i64,
                ) -> ::autumn_web::AutumnResult<::core::option::Option<::autumn_web::ledger::LedgerHighWater>> {
                    ::core::result::Result::Ok(
                        self.__autumn_ledger_settled_state(record_id).await?.high_water,
                    )
                }
            }
        }
    } else {
        quote! {}
    };

    let versioned_history_impl = if config.versioned {
        quote! {
            impl #pg_name {
                /// Retrieve paginated version history for a record.
                ///
                /// Entries are returned in chronological order (oldest first).
                /// Use [`::autumn_web::VersionFilter`] to restrict by time range
                /// or to paginate.
                ///
                /// This method is generated automatically when the repository
                /// is declared with `versioned = true`.
                pub async fn version_history(
                    &self,
                    record_id: i64,
                    filter: ::autumn_web::version_history::VersionFilter,
                ) -> ::autumn_web::AutumnResult<::autumn_web::version_history::VersionPage> {
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl as _;

                    // §1d: version_history is keyed by a single `record_id` and
                    // is paginated; per-shard ids are ambiguous (per-shard
                    // sequences can mint the same id on multiple shards) and a
                    // naive page merge would be wrong. Reject under cross-shard
                    // access rather than silently consulting one shard.
                    #version_history_cross_shard_guard

                    let __table_name: &str = #table_name;
                    let (limit, offset) = filter.limit_offset();
                    let page = filter.page();
                    let per_page = filter.per_page();
                    #version_history_tenant_setup

                    let mut conn = self.__autumn_acquire_read_conn().await?;

                    // #1996: the whole count + fetch + map is backend-forked. The
                    // Postgres arm keeps the `::bigint` / `::text` / `::timestamptz`
                    // / `changes::text` casts and the `Timestamptz` row/bind types;
                    // the SQLite arm drops every cast and uses `TimestamptzSqlite`
                    // (there is no `FromSql<Timestamptz, Sqlite>`), while producing
                    // the identical `(total, entries)` pair. The row struct + queries
                    // live inside each arm so only the selected arm is type-checked.
                    let (total, entries): (u64, Vec<::autumn_web::version_history::VersionEntry>) =
                        ::autumn_web::backend_select! {
                            pg => {{
                                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                                struct __AutumnVersionHistoryRow {
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    table_name: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    record_id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    op: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    actor: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    request_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    changes: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Timestamptz, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    recorded_at: ::autumn_web::time::Timestamp,
                                }
                                #vh_count_struct

                                let total: u64 = if filter.from.is_some() || filter.to.is_some() {
                                    let rows = ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT COUNT(*)::bigint AS count \
                                         FROM _autumn_version_history \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3::text IS NULL OR tenant_id = $3) \
                                         AND ($4::timestamptz IS NULL OR recorded_at >= $4) \
                                         AND ($5::timestamptz IS NULL OR recorded_at <= $5)"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__version_history_tenant_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(filter.from))
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(filter.to))
                                    .get_results::<__AutumnVersionHistoryCount>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;
                                    rows.into_iter().next().map(|r| r.count).unwrap_or(0).max(0) as u64
                                } else {
                                    let rows = ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT COUNT(*)::bigint AS count \
                                         FROM _autumn_version_history \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3::text IS NULL OR tenant_id = $3)"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__version_history_tenant_id)
                                    .get_results::<__AutumnVersionHistoryCount>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;
                                    rows.into_iter().next().map(|r| r.count).unwrap_or(0).max(0) as u64
                                };

                                let raw_rows: Vec<__AutumnVersionHistoryRow> = if filter.from.is_some() || filter.to.is_some() {
                                    ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT id, table_name, record_id, op, actor, request_id, \
                                         changes::text AS changes, recorded_at \
                                         FROM _autumn_version_history \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3::text IS NULL OR tenant_id = $3) \
                                         AND ($4::timestamptz IS NULL OR recorded_at >= $4) \
                                         AND ($5::timestamptz IS NULL OR recorded_at <= $5) \
                                         ORDER BY recorded_at ASC, id ASC \
                                         LIMIT $6 OFFSET $7"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__version_history_tenant_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(filter.from))
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Timestamptz>, _>(::autumn_web::db::SqlNullableTimestamp(filter.to))
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                    .get_results::<__AutumnVersionHistoryRow>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?
                                } else {
                                    ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT id, table_name, record_id, op, actor, request_id, \
                                         changes::text AS changes, recorded_at \
                                         FROM _autumn_version_history \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3::text IS NULL OR tenant_id = $3) \
                                         ORDER BY recorded_at ASC, id ASC \
                                         LIMIT $4 OFFSET $5"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__version_history_tenant_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                    .get_results::<__AutumnVersionHistoryRow>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?
                                };

                                let entries = #vh_map_rows;
                                (total, entries)
                            }},
                            sqlite => {{
                                #[derive(::autumn_web::reexports::diesel::QueryableByName)]
                                struct __AutumnVersionHistoryRow {
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    table_name: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::BigInt)]
                                    record_id: i64,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    op: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    actor: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>)]
                                    request_id: ::core::option::Option<::std::string::String>,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::Text)]
                                    changes: ::std::string::String,
                                    #[diesel(sql_type = ::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite, deserialize_as = ::autumn_web::db::SqlTimestamp)]
                                    recorded_at: ::autumn_web::time::Timestamp,
                                }
                                #vh_count_struct

                                let total: u64 = if filter.from.is_some() || filter.to.is_some() {
                                    let rows = ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT COUNT(*) AS count \
                                         FROM _autumn_version_history \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3 IS NULL OR tenant_id = $3) \
                                         AND ($4 IS NULL OR recorded_at >= $4) \
                                         AND ($5 IS NULL OR recorded_at <= $5)"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__version_history_tenant_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(filter.from))
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(filter.to))
                                    .get_results::<__AutumnVersionHistoryCount>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;
                                    rows.into_iter().next().map(|r| r.count).unwrap_or(0).max(0) as u64
                                } else {
                                    let rows = ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT COUNT(*) AS count \
                                         FROM _autumn_version_history \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3 IS NULL OR tenant_id = $3)"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__version_history_tenant_id)
                                    .get_results::<__AutumnVersionHistoryCount>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?;
                                    rows.into_iter().next().map(|r| r.count).unwrap_or(0).max(0) as u64
                                };

                                let raw_rows: Vec<__AutumnVersionHistoryRow> = if filter.from.is_some() || filter.to.is_some() {
                                    ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT id, table_name, record_id, op, actor, request_id, \
                                         changes, recorded_at \
                                         FROM _autumn_version_history \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3 IS NULL OR tenant_id = $3) \
                                         AND ($4 IS NULL OR recorded_at >= $4) \
                                         AND ($5 IS NULL OR recorded_at <= $5) \
                                         ORDER BY recorded_at ASC, id ASC \
                                         LIMIT $6 OFFSET $7"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__version_history_tenant_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(filter.from))
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::TimestamptzSqlite>, _>(::autumn_web::db::SqlNullableTimestamp(filter.to))
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                    .get_results::<__AutumnVersionHistoryRow>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?
                                } else {
                                    ::autumn_web::reexports::diesel::sql_query(
                                        "SELECT id, table_name, record_id, op, actor, request_id, \
                                         changes, recorded_at \
                                         FROM _autumn_version_history \
                                         WHERE table_name = $1 AND record_id = $2 \
                                         AND ($3 IS NULL OR tenant_id = $3) \
                                         ORDER BY recorded_at ASC, id ASC \
                                         LIMIT $4 OFFSET $5"
                                    )
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Text, _>(__table_name)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(record_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::Nullable<::autumn_web::reexports::diesel::sql_types::Text>, _>(__version_history_tenant_id)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(limit)
                                    .bind::<::autumn_web::reexports::diesel::sql_types::BigInt, _>(offset)
                                    .get_results::<__AutumnVersionHistoryRow>(&mut conn)
                                    .await
                                    .map_err(::autumn_web::AutumnError::from)?
                                };

                                let entries = #vh_map_rows;
                                (total, entries)
                            }},
                        };

                    Ok(::autumn_web::version_history::VersionPage {
                        entries,
                        total,
                        page,
                        per_page,
                    })
                }
            }
        }
    } else {
        quote! {}
    };

    // Generate the trait, impl, and extractor.
    //
    // Key design decisions:
    // - Native async fn (no #[async_trait]) — Rust 1.75+ supports this
    // - Trait methods use `-> impl Future` for object safety with Send bound
    // - Uses diesel-async RunQueryDsl for async .load()/.first() etc.
    // - Table/New/Update types must be in scope where the macro is invoked
    //   (the user brings them in via `use crate::models::*` or similar)

    // §1209: when `sharded`, the extractor resolves tenant → shard via the
    // framework's __autumn_resolve_repo_seed helper instead of pulling the
    // control pool from AppState. The sharded extractor requires `mut parts`
    // so it can call resolve_shard_key (which may extract from request headers).
    let from_request_parts_impl = if config.sharded {
        // Build the idempotency init for the sharded path (reads from `_parts`
        // directly, since the seed doesn't carry it).
        let sharded_idempotency_init = if commit_hooks_enabled {
            quote! {
                idempotency: _parts
                    .extensions
                    .get::<::autumn_web::idempotency::IdempotencyContext>()
                    .cloned(),
            }
        } else {
            quote! {}
        };
        let sharded_hooks_init = config.hooks_type.as_ref().map_or_else(
            || quote! {},
            |hooks_ident| quote! {
                hooks: <#hooks_ident as ::autumn_web::hooks::RepositoryHooksDefault>::autumn_default(),
            },
        );
        let sharded_register_hooks = if commit_hooks_enabled {
            quote! { #pg_name::__autumn_register_repository_commit_hooks(); }
        } else {
            quote! {}
        };
        let sharded_read_route = if config.primary_reads {
            quote! { ::autumn_web::repository::ReadRoute::Primary }
        } else {
            quote! { ::core::clone::Clone::clone(&__seed.read_route) }
        };
        quote! {
            impl ::autumn_web::reexports::axum::extract::FromRequestParts<::autumn_web::AppState> for #pg_name {
                type Rejection = ::autumn_web::AutumnError;

                async fn from_request_parts(
                    _parts: &mut ::autumn_web::reexports::http::request::Parts,
                    state: &::autumn_web::AppState,
                ) -> Result<Self, Self::Rejection> {
                    #sharded_register_hooks
                    let (__seed, __shard_set) =
                        ::autumn_web::sharding::__autumn_resolve_repo_seed(_parts, state).await?;
                    ::core::result::Result::Ok(Self {
                        pool: ::core::clone::Clone::clone(&__seed.pool),
                        #sharded_hooks_init
                        #sharded_idempotency_init
                        #tenant_init_field
                        #shards_some_field
                        __autumn_read_route: #sharded_read_route,
                        __autumn_statement_timeout_ms: __seed.statement_timeout_ms,
                        __autumn_slow_threshold: __seed.slow_query_threshold,
                        __autumn_route: ::core::clone::Clone::clone(&__seed.route),
                        #bcast_field_some_state
                    })
                }
            }
        }
    } else {
        // A boundary repository connects as the role of its boundary. When
        // roles are set but not this one, there is no pool: the repository
        // never falls back to the owner role.
        let pool_init = config.boundary.as_ref().map_or_else(
            || quote! {
                let pool = state.pool()
                    .ok_or_else(|| ::autumn_web::AutumnError::service_unavailable_msg("No database pool configured"))?
                    .clone();
            },
            |boundary| quote! {
                let pool = state.pool_for::<#boundary>()
                    .ok_or_else(|| ::autumn_web::AutumnError::service_unavailable_msg(
                        ::std::format!(
                            "Database role for boundary `{}` not configured",
                            <#boundary as ::autumn_web::db_roles::Boundary>::NAME
                        ),
                    ))?;
            },
        );
        quote! {
            // Extractor: pull pool from AppState (same pattern as Db extractor)
            impl ::autumn_web::reexports::axum::extract::FromRequestParts<::autumn_web::AppState> for #pg_name {
                type Rejection = ::autumn_web::AutumnError;

                async fn from_request_parts(
                    _parts: &mut ::autumn_web::reexports::http::request::Parts,
                    state: &::autumn_web::AppState,
                ) -> Result<Self, Self::Rejection> {
                    #pool_init
                    #extractor_init
                }
            }
        }
    };

    // For tenant-scoped sharded repos, implement `CrossShardRepository` so the
    // `CrossShard<Self>` extractor can build an across_tenants() fan-out repo
    // for admin endpoints that have no tenant to route on. Mirrors the routed
    // extractor's field init, but seeds tenant-free (across_tenants: true, no
    // idempotency context — cross-shard writes are rejected anyway).
    let cross_shard_repository_impl = if config.sharded && config.tenant_scoped {
        let register_hooks = if commit_hooks_enabled {
            quote! { #pg_name::__autumn_register_repository_commit_hooks(); }
        } else {
            quote! {}
        };
        let hooks_init = config.hooks_type.as_ref().map_or_else(
            || quote! {},
            |hooks_ident| quote! {
                hooks: <#hooks_ident as ::autumn_web::hooks::RepositoryHooksDefault>::autumn_default(),
            },
        );
        let idempotency_init = if commit_hooks_enabled {
            quote! { idempotency: ::core::option::Option::None, }
        } else {
            quote! {}
        };
        let cross_read_route = if config.primary_reads {
            quote! { ::autumn_web::repository::ReadRoute::Primary }
        } else {
            quote! { ::core::clone::Clone::clone(&__seed.read_route) }
        };
        quote! {
            impl ::autumn_web::sharding::CrossShardRepository for #pg_name {
                fn __autumn_from_cross_shard(
                    __seed: ::autumn_web::sharding::ShardRepositorySeed,
                    __set: ::autumn_web::sharding::ShardSet,
                ) -> Self {
                    #register_hooks
                    Self {
                        pool: ::core::clone::Clone::clone(&__seed.pool),
                        #hooks_init
                        #idempotency_init
                        across_tenants: true,
                        __autumn_shards: ::core::option::Option::Some(__set),
                        __autumn_shard_lease: ::core::option::Option::None,
                        __autumn_read_route: #cross_read_route,
                        __autumn_statement_timeout_ms: __seed.statement_timeout_ms,
                        __autumn_slow_threshold: __seed.slow_query_threshold,
                        __autumn_route: ::core::clone::Clone::clone(&__seed.route),
                        #bcast_field_none
                    }
                }
            }
        }
    } else {
        quote! {}
    };

    // The scoped query builder, `query()` (see `scoped_query`).
    let ScopedQueryItems {
        query_method: scoped_query_method,
        source_impls: scoped_query_source_impls,
    } = emit_scoped_query(&config, &pg_name);

    // For sharded + tenant_scoped repos, the cross-shard read dispatch acquires
    // its own read connection lazily inside the single-shard branch, so a dead
    // parent replica or exhausted parent pool can't fail the fan-out before
    // per-shard routing chooses each shard's own read route/fallback. Other
    // configs acquire up front in the trait method as before.
    let read_conn_acquire = if config.sharded && config.tenant_scoped {
        quote! {}
    } else {
        quote! { let mut conn = self.__autumn_acquire_read_conn().await?; }
    };

    // #1716: publish this repository's write surface (and any declared
    // invalidation edges) so the build can prove no write strands a cached read.
    let coherence_items = match generate_coherence_items(&config, &trait_def, &pg_name) {
        Ok(items) => items,
        Err(err) => return err.to_compile_error(),
    };

    let expanded = quote! {
        #coherence_items

        /// Generated repository trait with CRUD + derived queries.
        #vis trait #trait_name: Send + Sync {
            fn find_by_id(&self, id: i64) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<Option<#model_name>>> + Send;
            fn find_all(&self) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<Vec<#model_name>>> + Send;
            fn save(&self, new: &#new_name) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<#model_name>> + Send;
            fn update(&self, id: i64, changes: &#update_name) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<#model_name>> + Send;
            fn delete_by_id(&self, id: i64) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<()>> + Send;
            fn count(&self) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<i64>> + Send;
            fn exists_by_id(&self, id: i64) -> impl ::std::future::Future<Output = ::autumn_web::AutumnResult<bool>> + Send;
            #pagination_trait_method
            #list_trait_method
            #list_scoped_trait_method
            #cursor_page_trait_method
            #(#derived_trait_methods)*
            #soft_delete_trait_methods
            #bulk_trait_methods
            #search_trait_methods
            #search_page_scoped_trait_method
        }

        // Bridges this repository's tenant/soft-delete config to the model's
        // generated `preload` retain (see `preload_scope_impl`).
        #preload_scope_impl

        // Bridges this repository to `#model_name`'s many-to-many mutation
        // traits (see `M2mConnSource`).
        #m2m_conn_source_impl

        /// The generated repository.
        #vis struct #pg_name {
            #struct_fields
        }

        ::autumn_web::__sqlite_repository_alias!(#vis #sqlite_name = #pg_name);

        #from_request_parts_impl

        #cross_shard_repository_impl

        #clone_impl

        // Bounded-memory batched iteration (find_in_batches / find_each, #1395).
        #batch_source_impl

        // The scoped query builder behind `query()`.
        #scoped_query_source_impls

        #[allow(clippy::useless_let_if_seq)]
        impl #trait_name for #pg_name {
            async fn find_by_id(&self, id: i64) -> ::autumn_web::AutumnResult<Option<#model_name>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                #read_conn_acquire
                #find_by_id_impl
            }

            async fn find_all(&self) -> ::autumn_web::AutumnResult<Vec<#model_name>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                #read_conn_acquire
                #find_all_impl
            }

            async fn save(&self, new: &#new_name) -> ::autumn_web::AutumnResult<#model_name> {
                // #1379: normalize `#[normalize]` columns before the
                // `before_create` hook and the DB write. Validators and the
                // database see the canonical value. The probe arms, in order:
                // 1. `Noop`: returns the borrow. No clone (#2634).
                // 2. `Yes`: clones and normalizes.
                // 3. `No`: returns the borrow (a hand-written `New*`).
                // `Borrow` unifies the arms to `&#new_name`.
                #[allow(unused_imports)]
                use ::autumn_web::normalize::{
                    SpezNormalizeNo as _, SpezNormalizeNoop as _, SpezNormalizeYes as _,
                };
                #[allow(unused_imports)]
                use ::std::borrow::Borrow as _;
                let __autumn_normalized = (&&::autumn_web::normalize::SpezNormalize(new)).spez_normalize_insert();
                let new: &#new_name = __autumn_normalized.borrow();
                #save_body
            }

            async fn update(&self, id: i64, changes: &#update_name) -> ::autumn_web::AutumnResult<#model_name> {
                #update_body
            }

            async fn delete_by_id(&self, id: i64) -> ::autumn_web::AutumnResult<()> {
                #delete_body
            }

            async fn count(&self) -> ::autumn_web::AutumnResult<i64> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                #read_conn_acquire
                #count_impl
            }

            async fn exists_by_id(&self, id: i64) -> ::autumn_web::AutumnResult<bool> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                #read_conn_acquire
                #exists_by_id_impl
            }

            #pagination_impl_method
            #list_impl_method
            #list_scoped_impl_method
            #cursor_page_impl_method
            #(#derived_impl_methods)*
            #soft_delete_impl_methods

            async fn save_many(&self, new: &[#new_name]) -> ::autumn_web::AutumnResult<Vec<#model_name>> {
                // #1379: normalize each row before the bulk insert. Same probe
                // as `save`: only the `Yes` arm clones the batch.
                #[allow(unused_imports)]
                use ::autumn_web::normalize::{
                    SpezNormalizeManyNo as _, SpezNormalizeManyNoop as _, SpezNormalizeManyYes as _,
                };
                #[allow(unused_imports)]
                use ::std::borrow::Borrow as _;
                let __autumn_normalized = (&&::autumn_web::normalize::SpezNormalize(new)).spez_normalize_insert_many();
                let new: &[#new_name] = __autumn_normalized.borrow();
                #save_many_body
            }

            async fn save_many_skip_invalid(&self, new: &[#new_name]) -> ::autumn_web::AutumnResult<(Vec<#model_name>, Vec<(usize, ::autumn_web::AutumnError)>)> {
                // #2586: normalize before the per-row `#[validate]` pass, so a
                // skip-invalid import checks and stores the same canonical
                // value as `save_many`. Same probe as `save_many`.
                #[allow(unused_imports)]
                use ::autumn_web::normalize::{
                    SpezNormalizeManyNo as _, SpezNormalizeManyNoop as _, SpezNormalizeManyYes as _,
                };
                #[allow(unused_imports)]
                use ::std::borrow::Borrow as _;
                let __autumn_normalized = (&&::autumn_web::normalize::SpezNormalize(new)).spez_normalize_insert_many();
                let new: &[#new_name] = __autumn_normalized.borrow();
                #save_many_skip_invalid_body
            }

            async fn update_many(&self, ids: &[i64], changes: &#update_name) -> ::autumn_web::AutumnResult<Vec<#model_name>> {
                #update_many_body
            }

            async fn delete_many(&self, ids: &[i64]) -> ::autumn_web::AutumnResult<()> {
                #delete_many_body
            }

            #upsert_many_impl_method
            #search_impl_methods
            #search_page_scoped_impl_method
        }

        #[allow(clippy::useless_let_if_seq)]
        impl #pg_name {
            #history_flush_method
            #across_tenants_method
            #for_shard_method
            #find_all_one_shard_helper
            #find_by_id_one_shard_helper
            #count_one_shard_helper
            #exists_by_id_one_shard_helper
            #(#derived_one_shard_helpers)*
            #(#soft_delete_one_shard_helpers)*
            #search_one_shard_helpers
            #with_pool_method
            #counter_cache_recompute_methods
            #hook_support_methods
            #dependent_child_helper
            #retention_sweep_methods
            #position_impl_methods_ts

            /// Returns a clone of this repository whose generated read
            /// methods are pinned to the primary pool for the rest of the
            /// call chain — the read-your-writes escape hatch (#971).
            ///
            /// Use immediately after a write when replication lag would
            /// make a replica read stale:
            ///
            /// ```rust,ignore
            /// let created = repo.save(&new).await?;
            /// let fresh = repo.on_primary().find_by_id(created.id).await?;
            /// ```
            ///
            /// Mutating methods are unaffected — they always run on the
            /// primary.
            #[must_use]
            pub fn on_primary(&self) -> Self {
                let mut repo = ::core::clone::Clone::clone(self);
                repo.__autumn_read_route = ::autumn_web::repository::ReadRoute::Primary;
                repo
            }

            #find_in_batches_methods

            #scoped_query_method

            // Typed grouped aggregate queries (issue #1364).
            #grouped_aggregate_methods

            // Race-safe get-or-insert (find_or_create_by_*, issue #1382).
            #find_or_create_by_methods

            /// Eager-load associations for records returned by a finder.
            ///
            /// Wraps each record in [`Preloaded`](::autumn_web::preload::Preloaded)
            /// and loads every association named in `spec` with at most one
            /// batched `WHERE ... IN (...)` query per association level (plus
            /// one per nested level). No per-row fetches, and no implicit lazy
            /// loading — an un-preloaded association accessor returns
            /// [`NotLoaded`](::autumn_web::preload::NotLoaded).
            ///
            /// Preload SQL runs on the same read role as the finder (the
            /// repository's snapshotted [`ReadRoute`](::autumn_web::repository::ReadRoute)),
            /// so a replica-routed list keeps its preloads on the replica.
            ///
            /// ```rust,ignore
            /// let posts = repo.find_by_subreddit_id(id).await?;
            /// let posts = repo
            ///     .preload(posts, Post::preload().author().comments_with(Comment::preload().author()))
            ///     .await?;
            /// for post in &posts {
            ///     let author = post.author()?;        // typed accessor
            ///     for comment in post.comments()? { /* ... */ }
            /// }
            /// ```
            // Generic over the record and spec types so the `Preloadable` bound rests
            // on a generic parameter, not the concrete model. A bound on a concrete
            // type with no `Preloadable` impl is rejected eagerly; a bound on a
            // generic parameter is checked only at call sites. That keeps the method
            // available on repositories whose model is hand-written rather than
            // `#[model]`-generated — zero-column test models, say — which simply never
            // call `preload`. In normal use the record type is inferred from the
            // finder result, this repository's model.
            pub async fn preload<__Model, __Spec>(
                &self,
                records: ::std::vec::Vec<__Model>,
                spec: __Spec,
            ) -> ::autumn_web::AutumnResult<
                ::std::vec::Vec<::autumn_web::preload::Preloaded<__Model>>
            >
            where
                __Model: ::autumn_web::preload::Preloadable<Spec = __Spec>,
                // `Sync` (in addition to `Send`): the preload future borrows
                // `&spec` across an `.await`, so the future is only `Send` when
                // `__Spec: Sync`. `Preloadable::Spec` already requires `Sync`,
                // so this is always satisfied at call sites.
                __Spec: ::core::marker::Send + ::core::marker::Sync,
            {
                // Nothing to preload: skip acquiring a connection entirely.
                if records.is_empty() {
                    return ::core::result::Result::Ok(::std::vec::Vec::new());
                }
                // §1d: a cross-shard result set cannot be preloaded from a
                // single routed connection (associations may live on any
                // shard). Reject under across_tenants on a sharded repo.
                #preload_cross_shard_guard
                let mut conn = self.__autumn_acquire_read_conn().await?;
                let mut wrapped: ::std::vec::Vec<
                    ::autumn_web::preload::Preloaded<__Model>
                > = records
                    .into_iter()
                    .map(::autumn_web::preload::Preloaded::new)
                    .collect();
                // Publish the cross-tenant choice ambiently so every target's
                // tenant retain (including nested levels) honors it, the way
                // `across_tenants()` makes finders skip the tenant predicate.
                ::autumn_web::preload::PRELOAD_ACROSS_TENANTS
                    .scope(#preload_across_expr, async {
                        <__Model as ::autumn_web::preload::Preloadable>::load_associations(
                            &mut wrapped, &spec, &mut *conn,
                        ).await
                    })
                    .await?;
                ::core::result::Result::Ok(wrapped)
            }

            /// The read route this repository snapshot uses for generated
            /// read-only methods. Exposed for tests; not a public API.
            #[doc(hidden)]
            pub fn __autumn_read_route(&self) -> &::autumn_web::repository::ReadRoute {
                &self.__autumn_read_route
            }

            /// The effective read route for the current request, applying any
            /// read-your-own-writes pin from the task-local context.
            ///
            /// When the snapshot is `ReadPool(_)` and the RYWW task-local is
            /// pinned (a primary write occurred earlier in this request or the
            /// incoming session cookie is fresh), returns `Primary` and records
            /// a pin-redirect metric/trace event. All other cases return the
            /// snapshot unchanged.
            ///
            /// Exposed for tests; not a public API.
            #[doc(hidden)]
            pub fn __autumn_effective_read_route(&self) -> ::autumn_web::repository::ReadRoute {
                match &self.__autumn_read_route {
                    ::autumn_web::repository::ReadRoute::ReadPool(_)
                        if ::autumn_web::read_your_writes::is_pinned() =>
                    {
                        ::autumn_web::read_your_writes::note_pin_redirect();
                        ::autumn_web::repository::ReadRoute::Primary
                    }
                    other => ::core::clone::Clone::clone(other),
                }
            }

            /// The primary/write pool. Exposed for tests; not a public API.
            #[doc(hidden)]
            pub fn __autumn_write_pool(
                &self,
            ) -> &::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
                ::autumn_web::RuntimeConnection,
            > {
                &self.pool
            }

            /// Statement timeout in milliseconds (`Some(0)` = no limit, `None` =
            /// not configured, so the timeout of the database role applies).
            /// Exposed for tests; not a public API.
            #[doc(hidden)]
            pub fn __autumn_statement_timeout_ms(&self) -> ::core::option::Option<u64> {
                self.__autumn_statement_timeout_ms
            }

            /// Slow-query logging threshold.
            /// Exposed for tests; not a public API.
            #[doc(hidden)]
            pub fn __autumn_slow_threshold(&self) -> ::std::time::Duration {
                self.__autumn_slow_threshold
            }

            /// Acquire a primary-pool connection for mutating methods and
            /// pessimistic locks. Also used by `#[repository(scope = ...)]`
            /// generated endpoints; not part of the public surface.
            #[doc(hidden)]
            pub async fn __autumn_acquire_conn(
                &self,
            ) -> ::autumn_web::AutumnResult<
                ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Object<
                    ::autumn_web::RuntimeConnection,
                >,
            > {
                #unledgered_write_guard
                let result = self.__autumn_acquire_from(&self.pool).await;
                // Mark write only after a successful primary checkout, mirroring
                // the guard in `Db::from_request_parts`. A failed acquire (pool
                // exhausted, timeout) must not pin subsequent reads to primary.
                if result.is_ok() {
                    ::autumn_web::read_your_writes::mark_write();
                }
                result
            }

            /// Acquire a connection for a generated read-only method,
            /// following the repository's effective read route: the replica pool
            /// when one is configured and healthy (and no RYWW pin is active),
            /// otherwise the primary (#971, #1201).
            #[doc(hidden)]
            pub async fn __autumn_acquire_read_conn(
                &self,
            ) -> ::autumn_web::AutumnResult<
                ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Object<
                    ::autumn_web::RuntimeConnection,
                >,
            > {
                // Match by reference to avoid cloning `ReadRoute` on the common
                // (non-pinned) path. The pin check is inlined here so that
                // `__autumn_effective_read_route` (the test accessor) retains its
                // own clone-based return without adding overhead to the hot path.
                if ::autumn_web::read_your_writes::is_pinned() {
                    if matches!(
                        &self.__autumn_read_route,
                        ::autumn_web::repository::ReadRoute::ReadPool(_)
                    ) {
                        ::autumn_web::read_your_writes::note_pin_redirect();
                        return self.__autumn_acquire_from(&self.pool).await;
                    }
                }
                match &self.__autumn_read_route {
                    ::autumn_web::repository::ReadRoute::Primary => {
                        self.__autumn_acquire_from(&self.pool).await
                    }
                    ::autumn_web::repository::ReadRoute::ReadPool(pool) => {
                        self.__autumn_acquire_from(pool).await
                    }
                    ::autumn_web::repository::ReadRoute::Unavailable => {
                        ::core::result::Result::Err(
                            ::autumn_web::AutumnError::service_unavailable_msg(
                                "read replica is configured but not ready, and the \
                                 replica_fallback policy forbids primary reads",
                            ),
                        )
                    }
                }
            }

            async fn __autumn_acquire_from(
                &self,
                pool: &::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
                    ::autumn_web::RuntimeConnection,
                >,
            ) -> ::autumn_web::AutumnResult<
                ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Object<
                    ::autumn_web::RuntimeConnection,
                >,
            > {
                // Staging fault injection (#3071). Inert outside a fault scope.
                ::autumn_web::fault_injection::__database_fault().await?;
                let mut conn = pool.get().await.map_err(|e| {
                    ::autumn_web::reexports::tracing::error!(
                        "repository: failed to acquire database connection: {e}"
                    );
                    ::autumn_web::AutumnError::service_unavailable_msg(
                        ::std::format!("Database connection error: {e}")
                    )
                })?;
                let timeout_ms = self.__autumn_statement_timeout_ms;

                // `SET statement_timeout` is Postgres session syntax; SQLite rejects
                // it ("near \"SET\": syntax error"). SQLite also cannot enforce a
                // per-statement wall-clock timeout through the async connection
                // wrapper, because diesel's `SqliteConnection` exposes no interrupt or
                // progress-handler hook, so this arm cannot honor a configured
                // `database.statement_timeout`. Rather than ignore it silently,
                // autumn-web fails the boot fast whenever a non-zero
                // `statement_timeout` is configured under the sqlite backend
                // (`reject_sqlite_statement_timeout`, called from `create_pool`,
                // `create_topology`, and `create_shard_topology` in db.rs). That guard
                // means `timeout_ms` is unset or 0 by the time it reaches this arm, so
                // the no-op below is correct rather than a silent gap. `busy_timeout`,
                // installed at connection setup, still bounds lock waits; a real
                // statement timeout is tracked by #1996/#1910.
                ::autumn_web::backend_select! {
                    pg => {{
                        // `SET statement_timeout`, on the wire ahead of the method's first
                        // statement. No round trip.
                        ::autumn_web::__private::set_session_timeout(&mut *conn, timeout_ms)
                        .await
                        .map_err(|e| {
                            ::autumn_web::reexports::tracing::error!(
                                "repository: failed to set statement_timeout to {timeout_ms:?} ms: {e}"
                            );
                            ::autumn_web::AutumnError::service_unavailable_msg(
                                ::std::format!("Database initialization error: {e}")
                            )
                        })?;
                    }},
                    sqlite => {{
                        // Unreachable with a non-zero value: the boot guard
                        // `db::reject_sqlite_statement_timeout` fail-closes before
                        // any pool is built when `statement_timeout` is set.
                        let _ = timeout_ms;
                    }},
                }
                ::core::result::Result::Ok(conn)
            }

            /// Returns the route label for metrics, e.g. `"GET /users"`.
            /// Exposed for tests; not a public API.
            #[doc(hidden)]
            #[inline]
            pub fn __autumn_route_label(&self) -> &str {
                self.__autumn_route.as_deref().unwrap_or("unknown")
            }

            /// Pessimistic lock helper: SELECT FOR UPDATE the row with
            /// the given `id` inside a transaction, then call `f` with
            /// the locked record and the transaction connection.
            ///
            /// Returns `404 Not Found` if no row with `id` exists.
            pub async fn with_lock<F, T>(&self, id: i64, f: F) -> ::autumn_web::AutumnResult<T>
            where
                F: for<'c> ::core::ops::FnOnce(
                    #model_name,
                    &'c mut ::autumn_web::RuntimeConnection,
                ) -> ::autumn_web::reexports::scoped_futures::ScopedBoxFuture<'c, 'c, ::autumn_web::AutumnResult<T>>
                    + ::core::marker::Send + 'static,
                T: ::core::marker::Send + 'static,
            {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;

                // with_lock is a write (SELECT ... FOR UPDATE + mutation): reject
                // cross-shard across_tenants(). It locks only the routed shard and
                // drops tenant scoping, so a per-shard-reused id could lock/mutate
                // another tenant's row.
                #cross_shard_write_guard

                let mut conn = self.__autumn_acquire_conn().await?;
                ::autumn_web::__private::scoped_immediate_transaction::<T, ::autumn_web::AutumnError, _>(&mut *conn, |conn| {
                    async move {
                        let row = ::autumn_web::maybe_for_update!(#table_ident::table
                            .find(id).select(#model_name::as_select()))

                            .first::<#model_name>(conn)
                            .await
                            .optional()
                            .map_err(::autumn_web::AutumnError::from)?
                            .ok_or_else(|| ::autumn_web::AutumnError::not_found_msg(
                                format!("{} with id {} not found", stringify!(#model_name), id)
                            ))?;
                        f(row, conn).await
                    }
                    .scope_boxed()
                })
                .await
            }
        }

        #hook_inventory_registration
        #versioned_inventory_registration
        #ledgered_table_registration
        #sharded_inventory_registration
        #position_claim_registration
        #graph_inventory_registration
        #retention_inventory_registration
        #repl_registration

        #api_handlers

        #tenant_scoped_traits

        #upsert_set_ext_impl

        #upsert_execution_ext_impl

        #correlate_ext_impl

        #versioned_record_impl

        #ledgered_record_impl

        #versioned_history_impl

        #ledger_query_impl

        #search_compile_check

        #internal_hooks_defn
    };

    if config.declared_invalidation_edges {
        let writes = write_method_names(&config, &trait_def);
        // Also writes, but rolled up for the gate (see `write_method_names`):
        // the closure of `with_lock`, the insert of `find_or_create_by_*`, and
        // the scheduled retention sweep (not its dry run).
        let mut also: Vec<String> = vec![
            "with_lock".to_owned(),
            "__autumn_retention_sweep".to_owned(),
        ];
        also.extend(trait_def.items.iter().filter_map(|item| match item {
            TraitItem::Fn(f) if f.sig.ident.to_string().starts_with("find_or_create_by_") => {
                Some(f.sig.ident.to_string())
            }
            _ => None,
        }));
        invalidate_after_each_write(expanded, &pg_name, &writes, &also)
    } else {
        expanded
    }
}
