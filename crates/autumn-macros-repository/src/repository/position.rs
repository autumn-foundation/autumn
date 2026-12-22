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
/// unscoped); (2) take the scope's advisory lock, so two concurrent movers on
/// the *same* scope serialize, as do the insert, delete and rescope triggers,
/// while movers on *different* scopes never contend at all; (3) read the row's
/// position and the scope's length (a prior mover may have shifted it before
/// step 2's lock) and clamp the requested target into `[0, len-1]`; (4) lock
/// the rows from `current` to `target`, ordered by `id` — a FIXED global lock
/// order — and no other row; (5) in one `UPDATE`, set this row's position to
/// `target` and shift the rows between by one (toward `current`). The writes
/// and the row locks are `O(rows shifted)`; only the length read is a count
/// of the scope. A `soft_delete` repository additionally filters every query to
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

    let (live_filter, list_live_filter) = if config.soft_delete {
        (
            quote! { .filter(#table_ident::deleted_at.is_null()) },
            quote! { .filter(__autumn_list.field(#table_ident::deleted_at).is_null()) },
        )
    } else {
        (quote! {}, quote! {})
    };

    // `move_to`'s body, specialized at macro-expansion time for the scoped
    // vs. unscoped case — the scope column identifier simply does not exist
    // to reference in the unscoped case, so this can't be a runtime branch.
    let (scope_lookup, scope_filter, list_scope_filter) = scope_ident.as_ref().map_or_else(
        || (quote! {}, quote! {}, quote! {}),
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
                quote! { .filter(__autumn_list.field(#table_ident::#scope_ident).eq(__autumn_scope)) },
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
    // position as read under this transaction's advisory lock — and
    // `__autumn_len`.
    // move_up/move_down used to read the row's position in a separate, unlocked
    // query, compute an absolute target, then hand that stale index to move_to: a
    // TOCTOU window in which a concurrent mover could change the row's real
    // position between the read and move_to's re-read under the lock, landing the row
    // somewhere other than one step away, possibly in the wrong direction (#1358).
    // Generating move_up/move_down as standalone methods that compute their
    // relative target from the same `__autumn_current` this body reads
    // removes the external read, and with it the gap.
    let move_transaction_body =
        |row_ids: proc_macro2::TokenStream, target_expr: proc_macro2::TokenStream| {
            quote! {
                #scope_lookup
                #position_advisory_lock
                let __autumn_list =
                    ::autumn_web::reexports::diesel::alias!(#table_ident as autumn_position_list);
                loop {
                    // The moved row, the neighbor of `move_before`/`move_after`, and
                    // the length of the list: `(id, position, length)`.
                    let __autumn_rows: ::std::vec::Vec<(i64, i64, ::core::option::Option<i64>)> =
                        #table_ident::table
                            #scope_filter
                            #live_filter
                            .filter(#table_ident::id.eq_any(#row_ids))
                            .select((
                                #table_ident::id,
                                #table_ident::#position_ident,
                                __autumn_list
                                    #list_scope_filter
                                    #list_live_filter
                                    .select(::autumn_web::reexports::diesel::dsl::count_star())
                                    .single_value(),
                            ))
                            .load(conn)
                            .await
                            .map_err(::autumn_web::AutumnError::from)?;
                    let Some(&(_, __autumn_current, __autumn_len)) =
                        __autumn_rows.iter().find(|(rid, _, _)| *rid == id)
                    else {
                        return ::core::result::Result::Err(::autumn_web::AutumnError::not_found_msg(
                            format!("{} with id {id} not found", stringify!(#model_name)),
                        ));
                    };
                    let __autumn_len: i64 = __autumn_len.unwrap_or(0);
                    let __autumn_target: i64 = #target_expr;
                    if __autumn_target == __autumn_current {
                        break;
                    }
                    // Lock only the rows this move changes. The advisory lock already
                    // keeps every other mover, insert and delete out of the list.
                    let __autumn_first = __autumn_current.min(__autumn_target);
                    let __autumn_last = __autumn_current.max(__autumn_target);
                    let __autumn_locked: ::std::vec::Vec<i64> = ::autumn_web::maybe_for_update!(
                        #table_ident::table
                            #scope_filter
                            #live_filter
                            .filter(#table_ident::#position_ident.ge(__autumn_first))
                            .filter(#table_ident::#position_ident.le(__autumn_last))
                            .select(#table_ident::id)
                            .order(#table_ident::id.asc())
                    )
                    .load(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                    // A writer that skips the advisory lock (a table with no position
                    // triggers) removed or moved the row before this lock: read again.
                    if !__autumn_locked.contains(&id) {
                        continue;
                    }
                    let __autumn_step: i64 = if __autumn_target > __autumn_current { -1 } else { 1 };
                    ::autumn_web::reexports::diesel::update(
                        #table_ident::table
                            #scope_filter
                            #live_filter
                            .filter(#table_ident::#position_ident.ge(__autumn_first))
                            .filter(#table_ident::#position_ident.le(__autumn_last)),
                    )
                    .set(#table_ident::#position_ident.eq(
                        ::autumn_web::reexports::diesel::dsl::case_when(
                            #table_ident::id.eq(id),
                            __autumn_target.into_sql::<::autumn_web::reexports::diesel::sql_types::BigInt>(),
                        )
                        // Another row at the same position, in a list that was never
                        // contiguous, stays where it is.
                        .when(
                            #table_ident::#position_ident.eq(__autumn_current),
                            #table_ident::#position_ident,
                        )
                        .otherwise(#table_ident::#position_ident + __autumn_step),
                    ))
                    .execute(conn)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                    break;
                }
                ::core::result::Result::Ok(())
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
                // The advisory lock closes the id-order-vs-position-order row-lock
                // deadlock between this method and the compaction triggers, but a
                // concurrent delete or soft-delete can still win a row lock on one
                // of this scope's rows before reaching its own trigger's advisory
                // lock. That is a lock-type inversion — row lock then advisory
                // lock, against this method's advisory lock then row locks — which
                // Postgres's deadlock detector resolves by aborting one side with
                // `40P01`. Retry a bounded few times on that, or on the `40001`
                // serialization failure a stricter isolation level could raise,
                // rather than surface a transient deadlock as a hard failure. Same
                // classification `Db::tx_with` uses for its own retry loop (#1358).
                let mut __autumn_attempt: u32 = 0;
                loop {
                let __autumn_move_result = ::autumn_web::__private::scoped_immediate_transaction::<(), ::autumn_web::AutumnError, _>(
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
                    ::core::result::Result::Ok(()) => return ::core::result::Result::Ok(()),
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
        move_transaction_body(
            quote! { [id] },
            quote! { target.clamp(0, (__autumn_len - 1).max(0)) },
        ),
    );

    let move_up = move_method(
        quote! {
            /// Move this row one position toward index 0 within its scope.
            /// A no-op at the start of its scope.
        },
        quote! { move_up(&self, id: i64) },
        quote! {},
        move_transaction_body(
            quote! { [id] },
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
            quote! { [id] },
            quote! { (__autumn_current + 1).clamp(0, (__autumn_len - 1).max(0)) },
        ),
    );
    let move_up_down = quote! { #move_up #move_down };

    // `move_before` and `move_after` derive `other_id`'s position from the same
    // `__autumn_rows` read `move_transaction_body` makes for `id` under the
    // advisory lock, not a separate read before it, so there is no TOCTOU window
    // for a concurrent mover. An earlier version read `other_id`'s position before entering the
    // lock, so a concurrent move of `other_id` could land the row somewhere other
    // than immediately before or after the requested neighbor (#1358).
    // `__autumn_rows` is already filtered to `id`'s scope, so "not found in it"
    // doubles as the cross-scope check — a stricter one: it catches `other_id`
    // missing or soft-deleted the same way it catches a genuine cross-scope
    // mismatch, where the external lookup surfaced those as a 404 rather than this
    // 400. That behaviour change is intentional and minor: to the caller, "can't
    // find `other_id` in my scope" reads the same whichever cause applies.
    let other_target_lookup = |cmp_gt: proc_macro2::TokenStream,
                               adjust: proc_macro2::TokenStream| {
        quote! {
            {
                let ::core::option::Option::Some(&(_, __autumn_other, _)) =
                    __autumn_rows.iter().find(|(rid, _, _)| *rid == other_id)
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
            /// in the same read as `id`'s, under the scope's lock, inside the
            /// same transaction — see `position_impl_methods`'s doc comment.
        },
        quote! { move_before(&self, id: i64, other_id: i64) },
        quote! {
            if id == other_id {
                return ::core::result::Result::Ok(());
            }
        },
        move_transaction_body(
            quote! { [id, other_id] },
            other_target_lookup(quote! { > }, quote! { - 1 }),
        ),
    );

    let move_after = move_method(
        quote! {
            /// Move this row to immediately after `other_id` within their
            /// shared position scope. A no-op if `id == other_id`; returns
            /// `400 Bad Request` if `other_id` is not found in `id`'s scope
            /// (not in the table, soft-deleted, or genuinely in a different
            /// scope). Transaction-safe: `other_id`'s position is derived
            /// in the same read as `id`'s, under the scope's lock, inside the
            /// same transaction — see `position_impl_methods`'s doc comment.
        },
        quote! { move_after(&self, id: i64, other_id: i64) },
        quote! {
            if id == other_id {
                return ::core::result::Result::Ok(());
            }
        },
        move_transaction_body(
            quote! { [id, other_id] },
            other_target_lookup(quote! { < }, quote! { + 1 }),
        ),
    );
    let move_before_after = quote! { #move_before #move_after };

    quote! {
        #move_to
        #move_up_down
        #move_before_after
    }
}
