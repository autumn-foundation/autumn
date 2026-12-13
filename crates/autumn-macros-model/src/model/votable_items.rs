//! `#[votable]` item generation.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use autumn_macros_support::naming::pascal_to_snake;

use super::columns::column_ident;
use super::votable::{VotableSpec, VoteAggregate};

/// Emit everything a `#[votable]` declaration generates (#1362):
///
/// 1. a hidden, length-prefixed `mod __autumn_votable_{len}_{model}_{name}`
///    declaring the reaction edge table *and* a minimal projection of the
///    target table (`id`, the aggregate column, and `deleted_at` when the model
///    soft-deletes). Projecting the target keeps the codegen self-contained: it
///    needs no `crate::schema::*` in scope at the `#[model]` site and cannot
///    pick up a conflicting column type;
/// 2. a `{Model}Reactions` trait with `react` / `reaction_of`, blanket
///    implemented over `M2mConnSource<Model = #model_ident>` exactly like the
///    many-to-many mutation helpers, so method resolution stays unambiguous
///    when several models' reaction traits are in scope.
///
/// `react()` runs S1–S5 (lock target → read edge → toggle/flip/insert →
/// recompute the aggregate from ground truth → persist) inside one
/// `scoped_immediate_transaction`. The Postgres `SELECT ... FOR NO KEY UPDATE`
/// row lock is held from before the edge is read until commit, so concurrent
/// reactions on one target are serialized and the recomputed aggregate is
/// exact; `SQLite` gets strictly stronger mutual exclusion from `BEGIN
/// IMMEDIATE`, which is why `for_no_key_update()` lives only in the `pg` arm of
/// `backend_select!` (it is a parse error on `SQLite`, and the unselected arm
/// is never type-checked).
///
/// `pk_ident` is the model's primary-key field (resolved by the caller exactly
/// as the CRUD codegen resolves it). It is used for the `i64`-primary-key
/// compile-time guard, which addresses the Rust field. `pk_column` is the
/// physical primary-key column for the hidden target projection and the
/// `WHERE` filters — a model whose `#[id]` field is not named `id` (e.g.
/// `memo_id`) has no `id` column for S1/S5 to lock and update, and a
/// `#[diesel(column_name)]` rename must be honored there too (#2662).
///
/// `has_tenant_id` mirrors `has_deleted_at`: when the model carries a
/// `tenant_id` column the projection declares it and S1/S5 (and
/// `reaction_of`'s target probe) gain a second, tenant-filtered arm, selected
/// at runtime from `M2mConnSource::__autumn_m2m_tenant_scope()`. A model
/// without the column emits none of it and is byte-for-byte unchanged.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(super) fn emit_votable_items(
    model_ident: &syn::Ident,
    table_ident: &syn::Ident,
    vis: &syn::Visibility,
    spec: &VotableSpec,
    has_deleted_at: bool,
    has_tenant_id: bool,
    pk_ident: Option<&syn::Ident>,
    pk_column: &str,
) -> TokenStream {
    let model_snake = pascal_to_snake(&model_ident.to_string());
    // Length-prefixed for the same reason as the m2m join module: it keeps two
    // different (model, reaction name) pairs from colliding.
    let edge_mod = format_ident!(
        "__autumn_votable_{}_{model_snake}_{}",
        model_snake.len(),
        spec.name
    );
    let edge_table = format_ident!("{}", spec.table);
    let reactor_fk = format_ident!("{}", spec.reactor_fk);
    let target_fk = format_ident!("{}", spec.target_fk);
    let agg_column = format_ident!("{}", spec.column);
    let edge_table_name = spec.table.as_str();
    let table_name_str = table_ident.to_string();
    let agg_column_name = spec.column.as_str();
    // The target projection must name the model's real primary-key column:
    // `react()` locks and updates `WHERE #pk_column = $target_id`, and a
    // hard-coded `id` would miss (or worse, hit an unrelated column on) a
    // model whose `#[id]` field is named differently. `pk_column` is the
    // physical column — the caller resolves any `#[diesel(column_name)]`
    // rename (#2662) — so the `table!` declaration's SQL name is right.
    // A keyword column (`#[id] pub r#type: i64`) must come back as the raw
    // identifier `r#type`, or the hidden `diesel::table!` would not parse.
    let pk_column = column_ident(pk_column);
    let trait_ident = format_ident!("{model_ident}Reactions");
    let is_sum = spec.aggregate == VoteAggregate::Sum;

    // ── Compile-time guards ──────────────────────────────────────────────
    // The whole reaction surface is typed on `i64` ids: the hidden edge table
    // declares both foreign keys `Int8`, and `react(reactor_id: i64, target_id:
    // i64)` binds them directly. A UUID- or i32-keyed model would otherwise
    // compile the trait fine and only fail deep inside a Diesel bound (or, on
    // an i32 key, silently widen). Pin the model's own primary key here so the
    // error points at the model.
    let pk_guard = pk_ident.map(|pk| {
        quote! {
            const _: fn(&#model_ident) -> i64 = |__autumn_votable_model| {
                __autumn_votable_model.#pk
            };
        }
    });
    // The aggregate field must *be* `i64`, whatever it is spelled as
    // (`std::primitive::i64`, a type alias, …). The macro-level check only
    // rejects the definitely-wrong spellings with a directed message; this
    // guard is what actually enforces the type, by name resolution rather than
    // token text.
    let agg_ty_guard = quote! {
        const _: fn(&#model_ident) -> i64 = |__autumn_votable_model| {
            __autumn_votable_model.#agg_column
        };
    };
    // `by = <Reactor>` is otherwise never mentioned in the generated code — the edge
    // table stores a bare `i64` reactor fk — so a typo'd model name would compile
    // silently. Force its name resolution the way every other association attribute
    // does.
    //
    // Name resolution only, deliberately not a `ModelPrimaryKey<IdType = i64>` bound:
    // `by` accepts hand-written reactor structs (reddit-clone's `User` keeps
    // `password_hash` out of `#[model]`'s generated surface on purpose), and those
    // implement no framework trait to constrain. The reactor's `i64`-primary-key
    // requirement is documented contract; a non-BIGINT reactor fk fails loudly on
    // first use with a database type error, not silent corruption.
    let reactor_ident = &spec.reactor;
    let reactor_guard = quote! {
        const _: ::core::marker::PhantomData<#reactor_ident> =
            ::core::marker::PhantomData;
    };

    // ── The hidden module ────────────────────────────────────────────────
    let value_column_decl = spec.value_column.as_ref().map(|value_column| {
        let value_ident = format_ident!("{value_column}");
        quote! { #value_ident -> Int2, }
    });
    let deleted_at_decl = has_deleted_at.then(|| {
        quote! { deleted_at -> Nullable<Timestamp>, }
    });
    // Projected for the same reason `deleted_at` is: S1/S5 filter on it, so
    // the column has to exist in the hidden target `table!`.
    let tenant_id_decl = has_tenant_id.then(|| {
        quote! { tenant_id -> Text, }
    });
    let hidden_module = quote! {
        // Hidden Diesel declarations backing `#model_ident`'s `#[votable]`
        // reactions: the `#edge_table` edge table (keyed on the composite
        // `(#reactor_fk, #target_fk)` pair that is also the `ON CONFLICT`
        // arbiter) and a minimal `#table_ident` projection. Scoped to its own
        // module so it can never collide with the application's own
        // `crate::schema::#edge_table`.
        #[allow(
            missing_docs,
            unreachable_pub,
            clippy::all,
            clippy::pedantic,
            clippy::nursery
        )]
        mod #edge_mod {
            ::autumn_web::reexports::diesel::table! {
                #edge_table (#reactor_fk, #target_fk) {
                    #reactor_fk -> Int8,
                    #target_fk -> Int8,
                    #value_column_decl
                }
            }
            ::autumn_web::reexports::diesel::table! {
                #table_ident (#pk_column) {
                    #pk_column -> Int8,
                    #agg_column -> Int8,
                    #tenant_id_decl
                    #deleted_at_decl
                }
            }
            // Lets the tenant `EXISTS` subquery on the target appear inside a
            // query on the edge table (and any future cross-table predicate).
            ::autumn_web::reexports::diesel::allow_tables_to_appear_in_same_query!(
                #edge_table,
                #table_ident,
            );
        }
    };

    // ── Shared query fragments ───────────────────────────────────────────
    // `AND deleted_at IS NULL`, emitted only when the model actually has the
    // field — a model that does not soft-delete pays nothing (AC6).
    let live_filter = has_deleted_at.then(|| {
        quote! { .filter(#edge_mod::#table_ident::deleted_at.is_null()) }
    });
    let edge_of_reactor = quote! {
        #edge_mod::#edge_table::table
            .filter(#edge_mod::#edge_table::#reactor_fk.eq(reactor_id))
            .filter(#edge_mod::#edge_table::#target_fk.eq(target_id))
    };
    let not_found_msg = format!("{model_ident} not found");

    // ── Tenant isolation (PR #2177 review, P1) ───────────────────────────
    //
    // Through a `#[repository(..., tenant_scoped)]` repository, filtering the target by
    // primary key alone lets a caller who can guess an id react to another tenant's
    // row: an edge insert plus an aggregate UPDATE across the tenant boundary. So when
    // the model carries a `tenant_id` column, the predicate the repository's finders
    // would apply is resolved once up front and threaded through S1 (the locking
    // existence guard), S5 (the aggregate UPDATE), and `reaction_of`'s target probe.
    //
    // `__autumn_m2m_tenant_scope()` is three-valued and matches the finders exactly:
    // `Some(tenant)` scopes, `None` (non-`tenant_scoped`, or `across_tenants()`) does
    // not, and a `tenant_scoped` repository with no tenant context is an error before
    // anything is read or written.
    //
    // Both arms stay whole, statically-typed queries rather than one boxed query with a
    // conditional predicate: the `pg` arm of S1 carries `.for_no_key_update()`, which an
    // `into_boxed()` query cannot express. The call is emitted unconditionally, even
    // for a model with no `tenant_id` column, because it also carries the cross-shard
    // reject: on a sharded repository in `across_tenants()` mode there is no single
    // right shard for a reaction, and the guard errors before any connection is taken.
    let resolve_tenant = if has_tenant_id {
        quote! {
            let __tenant: ::core::option::Option<::std::string::String> =
                self.__autumn_m2m_tenant_scope()?;
        }
    } else {
        quote! {
            let _: ::core::option::Option<::std::string::String> =
                self.__autumn_m2m_tenant_scope()?;
        }
    };
    let tenant_filter = quote! {
        .filter(#edge_mod::#table_ident::tenant_id.eq(__t))
    };

    // S1's existence/soft-delete guard: `lock` adds the Postgres row lock,
    // `scoped` the tenant predicate.
    let target_probe = |scoped: bool, lock: bool| {
        let tenant_predicate = scoped.then(|| tenant_filter.clone());
        let lock_clause = lock.then(|| quote! { .for_no_key_update() });
        quote! {
            #edge_mod::#table_ident::table
                .filter(#edge_mod::#table_ident::#pk_column.eq(target_id))
                #tenant_predicate
                #live_filter
                .select(#edge_mod::#table_ident::#pk_column)
                #lock_clause
                .first::<i64>(conn)
                .await
                .optional()
                .map_err(::autumn_web::AutumnError::from)?
        }
    };
    let s1_arm = |lock: bool| {
        let unscoped = target_probe(false, lock);
        if has_tenant_id {
            let scoped = target_probe(true, lock);
            quote! {
                match __tenant {
                    ::core::option::Option::Some(ref __t) => { #scoped }
                    ::core::option::Option::None => { #unscoped }
                }
            }
        } else {
            unscoped
        }
    };
    let s1_pg = s1_arm(true);
    let s1_sqlite = s1_arm(false);

    // S5: persist the recomputed aggregate. Tenant-filtered on the same terms
    // as S1 — belt and braces, since S1 already proved the target is in this
    // tenant and holds its lock, but a zero-row S5 is the loud failure the
    // `__persisted == 0` guard below is there for.
    let aggregate_update = |scoped: bool| {
        let tenant_predicate = scoped.then(|| tenant_filter.clone());
        quote! {
            ::autumn_web::reexports::diesel::update(
                #edge_mod::#table_ident::table
                    .filter(#edge_mod::#table_ident::#pk_column.eq(target_id))
                    #tenant_predicate
                    #live_filter
            )
            .set(#edge_mod::#table_ident::#agg_column.eq(__aggregate))
            .execute(conn)
            .await
            .map_err(::autumn_web::AutumnError::from)?
        }
    };
    let s5_persist = if has_tenant_id {
        let scoped = aggregate_update(true);
        let unscoped = aggregate_update(false);
        quote! {
            let __persisted: usize = match __tenant {
                ::core::option::Option::Some(ref __t) => { #scoped }
                ::core::option::Option::None => { #unscoped }
            };
        }
    } else {
        let unscoped = aggregate_update(false);
        quote! { let __persisted: usize = #unscoped; }
    };

    // `reaction_of`'s tenant boundary. The edge table has no tenant column, so the
    // target row is the boundary: a target owned by another tenant has no visible
    // reaction here, which is `Ok(None)` rather than an error — the same thing the
    // reactor would see for a target with no edge. The predicate is an `EXISTS` on the
    // target projection folded into the edge lookup itself, not a separate probe: two
    // statements under READ COMMITTED would leave a TOCTOU window where a concurrent
    // tenant reassignment lands between them and the foreign edge leaks anyway.
    // Deliberately unlocked and not soft-delete filtered, mirroring `reaction_of`'s
    // stance of reporting the edge regardless.
    let reaction_of_tenant_exists = quote! {
        .filter(::autumn_web::reexports::diesel::dsl::exists(
            #edge_mod::#table_ident::table
                .filter(#edge_mod::#table_ident::#pk_column.eq(target_id))
                .filter(#edge_mod::#table_ident::tenant_id.eq(__t))
        ))
    };

    // ── S2: the reactor's current edge, S3: the three-way branch ─────────
    let (react_value_param, read_current, branch, aggregate_query) = if is_sum {
        let value_ident = format_ident!(
            "{}",
            spec.value_column
                .as_ref()
                .expect("sum mode always resolves a value column")
        );
        (
            Some(quote! { value: i16, }),
            quote! {
                let __current: ::core::option::Option<i16> = #edge_of_reactor
                    .select(#edge_mod::#edge_table::#value_ident)
                    .first::<i16>(conn)
                    .await
                    .optional()
                    .map_err(::autumn_web::AutumnError::from)?;
            },
            quote! {
                let (__new_value, __outcome) = match __current {
                    // (a) toggle-off: the same value again removes the edge.
                    ::core::option::Option::Some(__existing) if __existing == value => {
                        ::autumn_web::reexports::diesel::delete(#edge_of_reactor)
                            .execute(conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?;
                        (
                            ::core::option::Option::None,
                            ::autumn_web::repository::ReactionOutcome::Removed,
                        )
                    }
                    // (b) flip: replace the value in place, never a second row.
                    ::core::option::Option::Some(_) => {
                        ::autumn_web::reexports::diesel::update(#edge_of_reactor)
                            .set(#edge_mod::#edge_table::#value_ident.eq(value))
                            .execute(conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?;
                        (
                            ::core::option::Option::Some(value),
                            ::autumn_web::repository::ReactionOutcome::Flipped,
                        )
                    }
                    // (c) insert. The explicit `(reactor, target)` arbiter is
                    // load-bearing: an edge table may carry more than one
                    // unique constraint, and a bare `ON CONFLICT DO UPDATE`
                    // is a syntax error. Under the target-row lock the
                    // conflict arm is unreachable; it is emitted so that a
                    // lock-bypassing writer produces an idempotent update
                    // rather than a `23505` escaping to the caller.
                    ::core::option::Option::None => {
                        ::autumn_web::reexports::diesel::insert_into(
                            #edge_mod::#edge_table::table
                        )
                        .values((
                            #edge_mod::#edge_table::#reactor_fk.eq(reactor_id),
                            #edge_mod::#edge_table::#target_fk.eq(target_id),
                            #edge_mod::#edge_table::#value_ident.eq(value),
                        ))
                        .on_conflict((
                            #edge_mod::#edge_table::#reactor_fk,
                            #edge_mod::#edge_table::#target_fk,
                        ))
                        .do_update()
                        .set(
                            #edge_mod::#edge_table::#value_ident.eq(
                                ::autumn_web::reexports::diesel::upsert::excluded(
                                    #edge_mod::#edge_table::#value_ident
                                )
                            )
                        )
                        .execute(conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                        (
                            ::core::option::Option::Some(value),
                            ::autumn_web::repository::ReactionOutcome::Inserted,
                        )
                    }
                };
            },
            // `sum(SmallInt)` is typed `Nullable<BigInt>` by Diesel, so no
            // backend-specific cast is needed; the `NULL` (no edges) case is
            // coalesced in Rust rather than in SQL.
            quote! {
                let __total: ::core::option::Option<i64> = #edge_mod::#edge_table::table
                    .filter(#edge_mod::#edge_table::#target_fk.eq(target_id))
                    .select(::autumn_web::reexports::diesel::dsl::sum(
                        #edge_mod::#edge_table::#value_ident
                    ))
                    .get_result::<::core::option::Option<i64>>(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                let __aggregate: i64 = __total.unwrap_or(0);
            },
        )
    } else {
        (
            None,
            quote! {
                let __current: ::core::option::Option<i64> = #edge_of_reactor
                    .select(#edge_mod::#edge_table::#target_fk)
                    .first::<i64>(conn)
                    .await
                    .optional()
                    .map_err(::autumn_web::AutumnError::from)?;
            },
            quote! {
                let (__new_value, __outcome) = match __current {
                    // Count mode is unary membership: a repeat click can only
                    // toggle the row off, never flip it.
                    ::core::option::Option::Some(_) => {
                        ::autumn_web::reexports::diesel::delete(#edge_of_reactor)
                            .execute(conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?;
                        (
                            ::core::option::Option::None,
                            ::autumn_web::repository::ReactionOutcome::Removed,
                        )
                    }
                    ::core::option::Option::None => {
                        ::autumn_web::reexports::diesel::insert_into(
                            #edge_mod::#edge_table::table
                        )
                        .values((
                            #edge_mod::#edge_table::#reactor_fk.eq(reactor_id),
                            #edge_mod::#edge_table::#target_fk.eq(target_id),
                        ))
                        .on_conflict((
                            #edge_mod::#edge_table::#reactor_fk,
                            #edge_mod::#edge_table::#target_fk,
                        ))
                        .do_nothing()
                        .execute(conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                        (
                            ::core::option::Option::Some(1i16),
                            ::autumn_web::repository::ReactionOutcome::Inserted,
                        )
                    }
                };
            },
            quote! {
                let __aggregate: i64 = #edge_mod::#edge_table::table
                    .filter(#edge_mod::#edge_table::#target_fk.eq(target_id))
                    .count()
                    .get_result::<i64>(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
            },
        )
    };

    // One statically-typed lookup per (mode, scoped) combination, mirroring
    // `target_probe`: the scoped arms carry the single-snapshot tenant
    // `EXISTS`, the unscoped arms are byte-identical to the pre-tenant code.
    let reaction_of_lookup = |scoped: bool| {
        let tenant_predicate = scoped.then(|| reaction_of_tenant_exists.clone());
        if is_sum {
            let value_ident = format_ident!(
                "{}",
                spec.value_column
                    .as_ref()
                    .expect("sum mode always resolves a value column")
            );
            quote! {
                #edge_of_reactor
                    #tenant_predicate
                    .select(#edge_mod::#edge_table::#value_ident)
                    .first::<i16>(&mut conn)
                    .await
                    .optional()
                    .map_err(::autumn_web::AutumnError::from)
            }
        } else {
            quote! {
                {
                    let __row: ::core::option::Option<i64> = #edge_of_reactor
                        #tenant_predicate
                        .select(#edge_mod::#edge_table::#target_fk)
                        .first::<i64>(&mut conn)
                        .await
                        .optional()
                        .map_err(::autumn_web::AutumnError::from)?;
                    // Uniform `Option<i16>` in both modes: a present membership
                    // row reports `Some(1)`, so view/widget code is
                    // mode-independent.
                    ::core::result::Result::Ok(__row.map(|_| 1i16))
                }
            }
        }
    };
    let reaction_of_body = if has_tenant_id {
        let scoped = reaction_of_lookup(true);
        let unscoped = reaction_of_lookup(false);
        quote! {
            match __tenant {
                ::core::option::Option::Some(ref __t) => #scoped,
                ::core::option::Option::None => #unscoped,
            }
        }
    } else {
        reaction_of_lookup(false)
    };

    // ── Docs ─────────────────────────────────────────────────────────────
    let aggregate_word = if is_sum { "SUM(value)" } else { "COUNT(*)" };
    // Only documented where it can apply. A model without a `tenant_id`
    // column emits no tenant scoping at all, so promising it there would be a
    // lie — and the shape tests use exactly that to prove the zero-cost path.
    let (react_tenant_doc, react_tenant_not_found, react_tenant_error) = if has_tenant_id {
        (
            "This model has a `tenant_id` column, so a `tenant_scoped` \
             repository matches the target on it too: another tenant's \
             `target_id` is `NotFound` before any write. `across_tenants()` \
             opts out; a `tenant_scoped` repository with no tenant context is \
             an error.\n\n",
            ", or belongs to another tenant",
            "- An error when this repository is `tenant_scoped` and no tenant \
             context was established.\n",
        )
    } else {
        ("", "", "")
    };
    // Applies regardless of `has_tenant_id`: the scope call carrying the
    // reject is emitted unconditionally.
    let cross_shard_error = "- `AutumnError::bad_request` when this repository is sharded and in \
                             `across_tenants()` mode: there is no single right shard for a \
                             reaction, so cross-shard reactions are rejected.\n";
    let (reaction_of_tenant_doc, reaction_of_tenant_error) = if has_tenant_id {
        (
            "Tenant-isolated on the same terms as `react()`: through a \
             `tenant_scoped` repository, a target belonging to another tenant \
             reports `None` rather than that tenant's reaction.\n\n",
            "- An error when this repository is `tenant_scoped` and no tenant \
             context was established.\n",
        )
    } else {
        ("", "")
    };
    let trait_doc = format!(
        "Reaction helpers for `{model_ident}`'s `#[votable(by = {}, aggregate \
         = {})]` declaration: the `{}` edge table keyed on `({}, {})`, \
         aggregated into `{}.{}`.",
        spec.reactor,
        if is_sum { "sum" } else { "count" },
        spec.table,
        spec.reactor_fk,
        spec.target_fk,
        table_ident,
        spec.column,
    );
    let react_doc = format!(
        "Toggle / flip / insert this reactor's reaction on `target_id`, and \
         recompute `{}.{}` from ground truth in the **same** transaction, so a \
         reader never observes edge/aggregate disagreement.\n\
         \n\
         Race-safe: the target row is locked for the whole \
         read-decide-write-recompute window, so N concurrent calls converge to \
         at most one edge per `({}, {})` and the persisted aggregate always \
         equals `{aggregate_word}`.\n\
         \n\
         **Not idempotent — it is a toggle.** Calling it twice with the same \
         arguments reacts and then un-reacts. In particular, blindly retrying \
         a call that timed out (or whose response was lost) can *invert* the \
         outcome: the first attempt may well have committed. Callers that need \
         retry safety must dedupe above this layer — an idempotency key on the \
         HTTP request, or re-reading `reaction_of()` before retrying.\n\
         \n\
         Runs on its **own** pooled connection — it does not join an enclosing \
         `Db::tx`. Do not hold a `Db` extractor across this call on a small \
         pool.\n\
         \n\
         `value` is **not** validated: it is written to the edge table as \
         given, so the edge table's `CHECK` constraint is what keeps the sum \
         meaningful. Never bind it straight from a request body.\n\
         \n\
         {react_tenant_doc}\
         # Errors\n\
         \n\
         - `AutumnError::not_found` when `target_id` does not exist (or is \
         soft-deleted{react_tenant_not_found}).\n\
         {react_tenant_error}\
         {cross_shard_error}\
         - Any database error from the enclosing transaction.",
        table_ident, spec.column, spec.reactor_fk, spec.target_fk,
    );
    let reaction_of_doc = format!(
        "This reactor's current reaction on `target_id`, or `None`.\n\
         \n\
         A single indexed lookup on `{}`; safe to call per-row on a detail \
         page. For feed pages prefer rendering un-highlighted controls over an \
         N+1 — a batch accessor is tracked as a follow-up.\n\
         \n\
         A **read**: it routes per this repository's read route, so a \
         configured replica serves it, and it does not pin read-your-writes. \
         It can therefore lag a `react()` this request just committed — render \
         from the `Reaction` that `react()` returned instead of re-reading, or \
         use a `primary_reads` / `on_primary()` repository.\n\
         \n\
         {reaction_of_tenant_doc}\
         # Errors\n\
         \n\
         {reaction_of_tenant_error}\
         {cross_shard_error}\
         - Any database error.",
        spec.table,
    );

    quote! {
        // The aggregate column this model keeps from its reaction edges is a
        // framework-maintained column like a counter cache's, so it is
        // registered as a claim: a `#[derivation]` on another model naming
        // the same `(table, column)` would discard this aggregate on every
        // mutation and backfill, and the boot refuses the pair (#1769).
        ::autumn_web::reexports::inventory::submit! {
            ::autumn_web::derivation::CounterCacheClaim {
                model: ::core::stringify!(#model_ident),
                child_table: #edge_table_name,
                parent_table: #table_name_str,
                column: #agg_column_name,
                direct_sql: true,
                module_path: ::core::module_path!(),
            }
        }
        #hidden_module

        #pk_guard
        #agg_ty_guard
        #reactor_guard

        #[doc = #trait_doc]
        #vis trait #trait_ident {
            #[doc = #react_doc]
            fn react(
                &self,
                reactor_id: i64,
                target_id: i64,
                #react_value_param
            ) -> impl ::std::future::Future<
                Output = ::autumn_web::AutumnResult<::autumn_web::repository::Reaction>
            > + Send;

            #[doc = #reaction_of_doc]
            fn reaction_of(
                &self,
                reactor_id: i64,
                target_id: i64,
            ) -> impl ::std::future::Future<
                Output = ::autumn_web::AutumnResult<::core::option::Option<i16>>
            > + Send;
        }

        impl<__R> #trait_ident for __R
        where
            __R: ::autumn_web::repository::M2mConnSource<Model = #model_ident>
                + ::core::marker::Sync,
        {
            async fn react(
                &self,
                reactor_id: i64,
                target_id: i64,
                #react_value_param
            ) -> ::autumn_web::AutumnResult<::autumn_web::repository::Reaction> {
                use ::autumn_web::reexports::diesel::result::OptionalExtension as _;
                use ::autumn_web::reexports::diesel::{ExpressionMethods as _, QueryDsl as _};
                use ::autumn_web::reexports::diesel_async::RunQueryDsl as _;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                // #2319: the aggregate UPDATE and the edge writes record no
                // ledger revision, so a ledgered target or edge table refuses.
                ::autumn_web::ledger::refuse_out_of_band_write(#table_name_str, "votable aggregate")?;
                ::autumn_web::ledger::refuse_out_of_band_write(#edge_table_name, "votable edge")?;
                // Resolved before the connection is taken, so a tenant_scoped
                // repository with no tenant context fails closed without
                // occupying a pooled connection.
                #resolve_tenant
                let mut conn = self.__autumn_m2m_write_conn().await?;
                ::autumn_web::__private::scoped_immediate_transaction::<
                    ::autumn_web::repository::Reaction,
                    ::autumn_web::AutumnError,
                    _,
                >(&mut *conn, |conn| {
                    async move {
                        // S1: take the row lock on the target before anything
                        // is read, in the same statement as the existence and
                        // soft-delete guard. `FOR NO KEY UPDATE`, not `FOR
                        // UPDATE`: this transaction only ever writes the
                        // target's aggregate column, never its key. The weaker
                        // mode still conflicts with itself, so reactions on one
                        // target stay serialized, but does not conflict with the
                        // `FOR KEY SHARE` locks Postgres takes for foreign-key
                        // checks, so a concurrent `INSERT INTO comments
                        // (post_id) …` does not queue behind a vote. On SQLite
                        // the enclosing `BEGIN IMMEDIATE` already serializes
                        // writers, so the clause is redundant as well as
                        // unemittable.
                        let __target: ::core::option::Option<i64> =
                            ::autumn_web::backend_select! {
                                pg => { #s1_pg },
                                sqlite => { #s1_sqlite },
                            };
                        if __target.is_none() {
                            return ::core::result::Result::Err(
                                ::autumn_web::AutumnError::not_found_msg(#not_found_msg)
                            );
                        }

                        // S2 — safe: the target lock is held.
                        #read_current

                        // S3 — exactly one of delete / update / upsert.
                        #branch

                        // S4 — ground truth, not an accumulated delta, so any
                        // historical drift self-heals on the next reaction.
                        #aggregate_query

                        // S5 — persist, in the same transaction as S3.
                        #s5_persist

                        // Defense in depth: unreachable while S1's lock holds —
                        // the target existed and was live when we locked it, and
                        // nobody can delete or soft-delete it underneath us. If
                        // the lock strength ever regresses this fails loudly
                        // instead of committing an edge whose aggregate was
                        // silently dropped on the floor.
                        if __persisted == 0 {
                            return ::core::result::Result::Err(
                                ::autumn_web::AutumnError::not_found_msg(#not_found_msg)
                            );
                        }

                        ::core::result::Result::Ok(
                            ::autumn_web::repository::Reaction::__new(
                                __new_value,
                                __aggregate,
                                __outcome,
                            )
                        )
                    }
                    .scope_boxed()
                })
                .await
            }

            async fn reaction_of(
                &self,
                reactor_id: i64,
                target_id: i64,
            ) -> ::autumn_web::AutumnResult<::core::option::Option<i16>> {
                use ::autumn_web::reexports::diesel::result::OptionalExtension as _;
                use ::autumn_web::reexports::diesel::{ExpressionMethods as _, QueryDsl as _};
                use ::autumn_web::reexports::diesel_async::RunQueryDsl as _;
                #resolve_tenant
                // A read: routed per the repository's `ReadRoute`, and it does
                // not mark the read-your-writes pin.
                let mut conn = self.__autumn_m2m_read_conn().await?;
                #reaction_of_body
            }
        }
    }
}
