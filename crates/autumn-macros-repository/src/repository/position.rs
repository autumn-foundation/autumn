//! Token builders for `position` (ordered list) repositories.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use super::config::RepoConfig;

/// Generate the `move_to`/`move_before`/`move_after`/`move_up`/`move_down`
/// inherent methods for a `position(...)`-declaring repository (issue #1358).
/// Empty `TokenStream` when `config.position` is `None`, so every existing
/// repository's generated output is byte-for-byte unaffected.
///
/// `move_to` is the sole primitive that touches SQL; the other four compute
/// an absolute target index (an unlocked read of the current/neighbor
/// position — a benign race, since `move_to` itself re-reads under lock, see
/// below) and delegate. All five run in one `scoped_immediate_transaction`
/// each.
///
/// `move_to`'s algorithm: (1) look up the row's scope value (or `()` when
/// unscoped); (2) lock every row in that scope, ordered by `id` — a FIXED
/// global lock order, so two concurrent movers on the *same* scope serialize
/// against each other's first lock rather than deadlock (they always attempt
/// the same ascending-id order), while movers on *different* scopes never
/// contend at all; (3) re-derive the row's current position from that locked
/// set (a prior mover may have shifted it between step 1's unlocked read and
/// step 2's lock) and clamp the requested target into `[0, len-1]`; (4) shift
/// the rows strictly between `current` and `target` by one (toward `current`),
/// then set this row's position to `target` — `O(rows shifted)`, not
/// `O(table)`. A `soft_delete` repository additionally filters every query to
/// live rows (`deleted_at IS NULL`), matching the migration's compaction
/// triggers.
#[allow(clippy::too_many_lines)]
pub(super) fn position_impl_methods(config: &RepoConfig, table_ident: &syn::Ident) -> TokenStream {
    let Some(spec) = &config.position else {
        return quote! {};
    };
    let model_name = &config.model_name;
    let position_ident = format_ident!("{}", spec.column);
    let scope_ident = spec.scope.as_ref().map(|s| format_ident!("{}", s));

    let live_filter = if config.soft_delete {
        quote! { .filter(#table_ident::deleted_at.is_null()) }
    } else {
        quote! {}
    };

    // `move_to`'s body, specialized at macro-expansion time for the scoped
    // vs. unscoped case — the scope column identifier simply does not exist
    // to reference in the unscoped case, so this can't be a runtime branch.
    let (scope_lookup, scope_filter) = scope_ident.as_ref().map_or_else(
        || (quote! {}, quote! {}),
        |scope_ident| {
            (
                quote! {
                    let __autumn_scope: i64 = #table_ident::table
                        .find(id)
                        .select(#table_ident::#scope_ident)
                        #live_filter
                        .first(conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                },
                quote! { .filter(#table_ident::#scope_ident.eq(__autumn_scope)) },
            )
        },
    );

    // Same advisory-lock key the migration's insert-assign/delete-compact
    // triggers take (see `position_triggers_up_sql_for`) — taking it here
    // too, before the row-locking `SELECT`, closes a deadlock between
    // `move_to`'s fixed id-ordered row locks and the compaction trigger's
    // position-ordered `UPDATE`. Postgres-only; a no-op on `SQLite`.
    let position_lock_name = format!("{}_{}_assign", config.table_name, spec.column);
    let position_lock_scope_arg = scope_ident.as_ref().map_or_else(
        || quote! { ::core::option::Option::None },
        |_| quote! { ::core::option::Option::Some(__autumn_scope) },
    );
    let position_advisory_lock = quote! {
        ::autumn_web::__private::position_advisory_lock(conn, #position_lock_name, #position_lock_scope_arg)
            .await
            .map_err(::autumn_web::AutumnError::from)?;
    };

    // Shared transaction body for move_to/move_up/move_down, parameterized only on
    // how `__autumn_target` is computed from `__autumn_current` — the row's
    // position as of this transaction's own locked read — and `__autumn_len`.
    // move_up/move_down used to read the row's position in a separate, unlocked
    // query, compute an absolute target, then hand that stale index to move_to: a
    // TOCTOU window in which a concurrent mover could change the row's real
    // position between the read and move_to's locked re-read, landing the row
    // somewhere other than one step away, possibly in the wrong direction (#1358).
    // Generating move_up/move_down as standalone methods that compute their
    // relative target from the same locked `__autumn_current` this body reads
    // removes the external read, and with it the gap.
    let scope_rows = quote! {
        #table_ident::table
            #scope_filter
            #live_filter
            .select((#table_ident::id, #table_ident::#position_ident))
            .order(#table_ident::id.asc())
    };
    let move_transaction_body = |target_expr: proc_macro2::TokenStream| {
        quote! {
            #scope_lookup
            #position_advisory_lock
            let __autumn_locked: ::std::vec::Vec<(i64, i64)> = if __autumn_skip_locked {
                let __autumn_free: ::std::vec::Vec<(i64, i64)> =
                    ::autumn_web::__maybe_for_update_skip_locked!(#scope_rows)
                        .load(conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)?;
                let __autumn_total: i64 = #table_ident::table
                    #scope_filter
                    #live_filter
                    .count()
                    .get_result(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                if __autumn_total != __autumn_free.len() as i64 {
                    // Another transaction holds a row of this scope.
                    return ::core::result::Result::Ok(false);
                }
                __autumn_free
            } else {
                ::autumn_web::maybe_for_update!(#scope_rows)
                    .load(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?
            };
            let Some(&(_, __autumn_current)) =
                __autumn_locked.iter().find(|(rid, _)| *rid == id)
            else {
                return ::core::result::Result::Err(::autumn_web::AutumnError::not_found_msg(
                    format!("{} with id {id} not found", stringify!(#model_name)),
                ));
            };
            let __autumn_len = __autumn_locked.len() as i64;
            let __autumn_target = #target_expr;
            if __autumn_target != __autumn_current {
                if __autumn_target > __autumn_current {
                    ::autumn_web::reexports::diesel::update(
                        #table_ident::table
                            #scope_filter
                            #live_filter
                            .filter(#table_ident::#position_ident.gt(__autumn_current))
                            .filter(#table_ident::#position_ident.le(__autumn_target)),
                    )
                    .set(#table_ident::#position_ident.eq(#table_ident::#position_ident - 1))
                    .execute(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                } else {
                    ::autumn_web::reexports::diesel::update(
                        #table_ident::table
                            #scope_filter
                            #live_filter
                            .filter(#table_ident::#position_ident.ge(__autumn_target))
                            .filter(#table_ident::#position_ident.lt(__autumn_current)),
                    )
                    .set(#table_ident::#position_ident.eq(#table_ident::#position_ident + 1))
                    .execute(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                }
                ::autumn_web::reexports::diesel::update(#table_ident::table.find(id))
                    .set(#table_ident::#position_ident.eq(__autumn_target))
                    .execute(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
            }
            ::core::result::Result::Ok(true)
        }
    };

    // Wraps `body` (from `move_transaction_body`) in the retry-wrapped
    // `pub async fn #sig` shell every move_* method shares: connection
    // acquisition, the deadlock/serialization-failure retry loop (Codex
    // review — see the doc comment on the loop below), and the
    // `scoped_immediate_transaction` call.
    let move_method = |doc: proc_macro2::TokenStream,
                       sig: proc_macro2::TokenStream,
                       pre_check: proc_macro2::TokenStream,
                       body: proc_macro2::TokenStream| {
        quote! {
            #doc
            pub async fn #sig -> ::autumn_web::AutumnResult<()> {
                #pre_check
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                use ::autumn_web::reexports::diesel_async::AsyncConnection;
                use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
                let mut conn = self.__autumn_acquire_conn().await?;
                // The advisory lock serializes moves with the compaction
                // triggers. But a delete or soft-delete locks its row first and
                // takes the advisory lock in its trigger, the reverse of the
                // order here. So a move that finds a locked row ends its
                // transaction, which frees the advisory lock, and starts again.
                // When a row stays locked, `position_skips_locked_rows` makes the
                // move wait for it. That attempt can meet a deadlock (`40P01`).
                // The move retries that, and a serialization failure (`40001`),
                // two times, as `Db::tx_with` does.
                let mut __autumn_retries: u32 = 0;
                let mut __autumn_attempt: u32 = 0;
                loop {
                let __autumn_skip_locked =
                    ::autumn_web::__private::position_skips_locked_rows(__autumn_retries);
                let __autumn_move_result = ::autumn_web::__private::scoped_immediate_transaction::<bool, ::autumn_web::AutumnError, _>(
                    &mut *conn,
                    |conn| {
                        async move {
                            #body
                        }
                        .scope_boxed()
                    },
                )
                .await;
                match __autumn_move_result {
                    ::core::result::Result::Ok(true) => return ::core::result::Result::Ok(()),
                    ::core::result::Result::Ok(false) => {
                        __autumn_retries += 1;
                        ::autumn_web::__private::position_retry_delay().await;
                    }
                    ::core::result::Result::Err(__autumn_move_err) => {
                        if __autumn_attempt < 2
                            && ::autumn_web::__private::is_retryable_txn_error(&__autumn_move_err)
                        {
                            __autumn_attempt += 1;
                            continue;
                        }
                        return ::core::result::Result::Err(__autumn_move_err);
                    }
                }
                }
            }
        }
    };

    let move_to = move_method(
        quote! {
            /// Move this row to absolute index `target` within its position
            /// scope, clamped into `[0, len-1]`. Transaction-safe: see
            /// `position_impl_methods`'s doc comment for the locking scheme.
        },
        quote! { move_to(&self, id: i64, target: i64) },
        quote! {},
        move_transaction_body(quote! { target.clamp(0, (__autumn_len - 1).max(0)) }),
    );

    let move_up = move_method(
        quote! {
            /// Move this row one position toward index 0 within its scope.
            /// A no-op at the start of its scope.
        },
        quote! { move_up(&self, id: i64) },
        quote! {},
        move_transaction_body(
            quote! { (__autumn_current - 1).clamp(0, (__autumn_len - 1).max(0)) },
        ),
    );

    let move_down = move_method(
        quote! {
            /// Move this row one position away from index 0 within its scope.
            /// A no-op at the end of its scope.
        },
        quote! { move_down(&self, id: i64) },
        quote! {},
        move_transaction_body(
            quote! { (__autumn_current + 1).clamp(0, (__autumn_len - 1).max(0)) },
        ),
    );
    let move_up_down = quote! { #move_up #move_down };

    // `move_before` and `move_after` derive `other_id`'s position from the same
    // `__autumn_locked` row set `move_transaction_body` already loads for `id`,
    // not a separate unlocked read, so there is no TOCTOU window for a concurrent
    // mover. An earlier version read `other_id`'s position before entering the
    // lock, so a concurrent move of `other_id` could land the row somewhere other
    // than immediately before or after the requested neighbor (#1358).
    // `__autumn_locked` is already filtered to `id`'s scope, so "not found in it"
    // doubles as the cross-scope check — a stricter one: it catches `other_id`
    // missing or soft-deleted the same way it catches a genuine cross-scope
    // mismatch, where the external lookup surfaced those as a 404 rather than this
    // 400. That behaviour change is intentional and minor: to the caller, "can't
    // find `other_id` in my scope" reads the same whichever cause applies.
    let other_target_lookup = |cmp_gt: proc_macro2::TokenStream,
                               adjust: proc_macro2::TokenStream| {
        quote! {
            {
                let ::core::option::Option::Some(&(_, __autumn_other)) =
                    __autumn_locked.iter().find(|(rid, _)| *rid == other_id)
                else {
                    return ::core::result::Result::Err(::autumn_web::AutumnError::bad_request_msg(
                        format!(
                            "{} {other_id} is not in the same position scope as {id}",
                            stringify!(#model_name)
                        ),
                    ));
                };
                if __autumn_current #cmp_gt __autumn_other {
                    __autumn_other
                } else {
                    __autumn_other #adjust
                }
            }
        }
    };

    let move_before = move_method(
        quote! {
            /// Move this row to immediately before `other_id` within their
            /// shared position scope. A no-op if `id == other_id`; returns
            /// `400 Bad Request` if `other_id` is not found in `id`'s scope
            /// (not in the table, soft-deleted, or genuinely in a different
            /// scope). Transaction-safe: `other_id`'s position is derived
            /// from the same locked row set `id`'s is, inside the same
            /// transaction — see `position_impl_methods`'s doc comment.
        },
        quote! { move_before(&self, id: i64, other_id: i64) },
        quote! {
            if id == other_id {
                return ::core::result::Result::Ok(());
            }
        },
        move_transaction_body(other_target_lookup(quote! { > }, quote! { - 1 })),
    );

    let move_after = move_method(
        quote! {
            /// Move this row to immediately after `other_id` within their
            /// shared position scope. A no-op if `id == other_id`; returns
            /// `400 Bad Request` if `other_id` is not found in `id`'s scope
            /// (not in the table, soft-deleted, or genuinely in a different
            /// scope). Transaction-safe: `other_id`'s position is derived
            /// from the same locked row set `id`'s is, inside the same
            /// transaction — see `position_impl_methods`'s doc comment.
        },
        quote! { move_after(&self, id: i64, other_id: i64) },
        quote! {
            if id == other_id {
                return ::core::result::Result::Ok(());
            }
        },
        move_transaction_body(other_target_lookup(quote! { < }, quote! { + 1 })),
    );
    let move_before_after = quote! { #move_before #move_after };

    quote! {
        #move_to
        #move_up_down
        #move_before_after
    }
}
