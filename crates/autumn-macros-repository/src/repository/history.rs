//! Token builders for `#[version_history]` and ledgered writes.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use super::config::RepoConfig;

/// Parse `#[version_history(sensitive = ["col1", "col2"])]` from a trait's
/// outer attributes. Accumulates columns from ALL `#[version_history(...)]`
/// attributes (so columns may be split across multiple attributes).
/// Returns a `syn::Error` if any attribute contains a typo or unsupported
/// key, or if an array element is not a string literal — converting
/// silently-missed sensitive columns into a hard compile error.
pub(super) fn parse_version_history_sensitive(
    attrs: &[syn::Attribute],
) -> syn::Result<Vec<String>> {
    let mut cols: Vec<String> = Vec::new();
    for attr in attrs {
        if attr.path().is_ident("version_history") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("sensitive") {
                    let value = meta.value()?;
                    let arr: syn::ExprArray = value.parse()?;
                    for elem in arr.elems {
                        match elem {
                            syn::Expr::Lit(syn::ExprLit {
                                lit: syn::Lit::Str(s),
                                ..
                            }) => cols.push(s.value()),
                            other => {
                                return Err(syn::Error::new_spanned(
                                    other,
                                    "sensitive column names must be string literals (e.g. `sensitive = [\"my_col\"]`)",
                                ));
                            }
                        }
                    }
                    Ok(())
                } else {
                    Err(meta.error(
                        "unknown version_history key; expected `sensitive = [\"col\", ...]`",
                    ))
                }
            })?;
        }
    }
    Ok(cols)
}

/// Generate the token stream for a version-history INSERT into
/// `_autumn_version_history`. This is emitted inside an already-open
/// transaction so no extra nesting is needed.
///
/// Parameters:
/// - `table_name_str` — the literal string table name (e.g. `"posts"`)
/// - `op` — `"insert"`, `"update"`, or `"delete"`
/// - `with_ctx` — when `true` a `MutationContext` variable named `ctx`
///   is in scope; actor / `request_id` are taken from it.
///   When `false` the actor is read from the ambient current-actor scope
///   (`Current::actor()`), falling back to `SYSTEM_ACTOR`, and `request_id` is
///   `NULL`.
/// - `record_expr` — token stream for the record value (implements `Serialize`)
/// - `before_expr` — token stream for the "before" record value for updates
///   (same type; ignored for inserts/deletes).
/// - `conn_ident` — identifier of the `&mut AsyncPgConnection`-like variable
// #1996: the write path forks into pg / sqlite `backend_select!` arms (drop the
// `$7::jsonb` cast, bind `recorded_at` explicitly on SQLite), which pushes this
// token builder just past the line lint. #1699 adds the `ledgered` flag, which
// selects whether a ledger revision is appended alongside the history row —
// one more parameter than the arg lint allows, and splitting the tuple would
// only rename the same eight values.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(super) fn vh_insert_ts(
    table_name_str: &str,
    op: &str,
    with_ctx: bool,
    record_expr: &TokenStream,
    before_expr: Option<&TokenStream>,
    conn_ident: &TokenStream,
    model_ident: &proc_macro2::Ident,
    ledgered: bool,
) -> TokenStream {
    // Choose the version-history actor. Hooked repos read the per-record
    // `MutationContext` (already seeded from the ambient current actor, and
    // overridable by a `before_*` hook). Non-hooked repos have no `ctx`, so they
    // read the ambient current actor directly. Both fall back to the canonical
    // `SYSTEM_ACTOR` when no actor is in scope.
    //
    // The resolved actor is only ever read as `&str` (`VersionHistoryWrite.actor`,
    // `LedgerAppend.actor`), so it is borrowed rather than owned: straight out of
    // `ctx` on the hooked path (the same borrow `__vh_request_id` already holds
    // across the awaits below), out of a local holding the ambient actor on the
    // non-hooked one, and the `&'static` `SYSTEM_ACTOR` otherwise. That saves a
    // `String` per versioned write — the `ctx.actor` copy, or the
    // `SYSTEM_ACTOR.to_string()` fallback.
    let actor_bind_ts = if with_ctx {
        quote! {
            let __vh_actor: &str = ctx
                .actor
                .as_ref()
                .map(::autumn_web::auth::PrincipalId::as_str)
                .unwrap_or(::autumn_web::version_history::VersionEntry::SYSTEM_ACTOR);
        }
    } else {
        quote! {
            let __vh_actor_scoped: ::core::option::Option<::autumn_web::auth::PrincipalId> =
                ::autumn_web::current::Current::actor();
            let __vh_actor: &str = __vh_actor_scoped
                .as_ref()
                .map(::autumn_web::auth::PrincipalId::as_str)
                .unwrap_or(::autumn_web::version_history::VersionEntry::SYSTEM_ACTOR);
        }
    };
    let request_id_ts = if with_ctx {
        quote! { ctx.request_id.as_deref() }
    } else {
        quote! { ::core::option::Option::None::<&str> }
    };

    // #2429: the `__vh_json` / `__vh_before_json` / `__vh_after_json` bindings are
    // freshly serialized per mutation and feed nothing but the diff, so they go to
    // the `*_owned` entry points by value. Those move each retained column name
    // and value straight into the `ColumnChange`, where the `&Value` variants had
    // to clone and then drop each one — two allocations and two drops per retained
    // field on the audit-trail write path of every versioned repository. Output is
    // identical (`crates/autumn-web/src/version_history.rs` holds the owned and borrowed
    // functions to an exact parity matrix); do not reintroduce a borrow here.
    let changes_ts = vh_changes_ts(op, record_expr, before_expr, model_ident);

    let table_name_ts = table_name_str.to_string();
    let op_variant = version_op_variant(op);

    // #1699: a ledgered repository appends an immutable, hash-chained revision
    // alongside the version-history row, in the same already-open transaction.
    // Emitted here rather than at each call site so every write path version
    // history already covers is covered by the ledger too, by construction.
    let ledger_ts = if ledgered {
        ledger_append_ts(
            &table_name_ts,
            op,
            record_expr,
            before_expr,
            conn_ident,
            model_ident,
        )
    } else {
        quote! {}
    };

    quote! {
        {
            let __vh_changes_str: ::std::string::String = #changes_ts;
            let __vh_record_id: i64 = {
                use ::autumn_web::version_history::VersionedRecord as _;
                (#record_expr).version_record_id()
            };
            let __vh_tenant_id: ::core::option::Option<&str> = {
                use ::autumn_web::version_history::VersionedRecord as _;
                (#record_expr).version_tenant_id()
            };
            #actor_bind_ts
            let __vh_request_id: ::core::option::Option<&str> = #request_id_ts;
            // The statement itself — both backend arms, all seven binds — lives
            // in `autumn_web::version_history` rather than here. It is fully
            // monomorphic (a concrete `RuntimeConnection`, primitive binds,
            // nothing model-specific), so inlining it at each of this macro's
            // ~30 mutation sites only made every versioned repository bigger.
            ::autumn_web::version_history::append_version_history(
                &mut *#conn_ident,
                &::autumn_web::version_history::VersionHistoryWrite {
                    table_name: #table_name_ts,
                    tenant_id: __vh_tenant_id,
                    record_id: __vh_record_id,
                    op: #op_variant,
                    actor: __vh_actor,
                    request_id: __vh_request_id,
                    changes_json: __vh_changes_str.as_str(),
                },
            )
            .await?;
            #ledger_ts
        }
    }
}

/// The serialized column diff of one version-history row. Expands to a
/// `String` expression.
pub(super) fn vh_changes_ts(
    op: &str,
    record_expr: &TokenStream,
    before_expr: Option<&TokenStream>,
    model_ident: &proc_macro2::Ident,
) -> TokenStream {
    match op {
        "insert" => quote! {
            {
                use ::autumn_web::version_history::VersionedRecord as _;
                let __vh_json = (#record_expr).version_column_values();
                let __vh_changes = ::autumn_web::version_history::compute_insert_changes_owned(__vh_json, <#model_ident as ::autumn_web::version_history::VersionedRecord>::version_sensitive_columns());
                ::autumn_web::reexports::serde_json::to_string(&__vh_changes)
                    .unwrap_or_else(|_| "[]".to_string())
            }
        },
        "delete" => quote! {
            {
                use ::autumn_web::version_history::VersionedRecord as _;
                let __vh_json = (#record_expr).version_column_values();
                let __vh_changes = ::autumn_web::version_history::compute_delete_changes_owned(__vh_json, <#model_ident as ::autumn_web::version_history::VersionedRecord>::version_sensitive_columns());
                ::autumn_web::reexports::serde_json::to_string(&__vh_changes)
                    .unwrap_or_else(|_| "[]".to_string())
            }
        },
        _ => {
            // "update" — needs before and after
            let before = before_expr.unwrap_or(record_expr);
            quote! {
                {
                    use ::autumn_web::version_history::VersionedRecord as _;
                    let __vh_before_json = (#before).version_column_values();
                    let __vh_after_json = (#record_expr).version_column_values();
                    let __vh_changes = ::autumn_web::version_history::compute_diff_owned(__vh_before_json, __vh_after_json, <#model_ident as ::autumn_web::version_history::VersionedRecord>::version_sensitive_columns());
                    ::autumn_web::reexports::serde_json::to_string(&__vh_changes)
                        .unwrap_or_else(|_| "[]".to_string())
                }
            }
        }
    }
}

/// Collect one row of a bulk write into the batch that [`vh_batch_ts`] opens
/// (#3345).
///
/// Same inputs as [`vh_insert_ts`]. Sends no statement. The flush
/// ([`ledger_flush_ts`]) runs the checks after the reload, in the order of
/// [`ledger_append_ts`].
pub(super) fn vh_collect_ts(
    op: &str,
    with_ctx: bool,
    record_expr: &TokenStream,
    before_expr: Option<&TokenStream>,
    model_ident: &proc_macro2::Ident,
    ledgered: bool,
) -> TokenStream {
    let changes_ts = vh_changes_ts(op, record_expr, before_expr, model_ident);
    let op_variant = version_op_variant(op);
    let (actor_ts, request_id_ts) = if with_ctx {
        (
            quote! {
                ctx.actor
                    .as_ref()
                    .map(::autumn_web::auth::PrincipalId::as_str)
                    .unwrap_or(::autumn_web::version_history::VersionEntry::SYSTEM_ACTOR)
            },
            quote! { ctx.request_id.as_deref() },
        )
    } else {
        // `vh_batch_ts` reads the ambient actor one time for the batch.
        (
            quote! {
                __vh_actor_scoped
                    .as_ref()
                    .map(::autumn_web::auth::PrincipalId::as_str)
                    .unwrap_or(::autumn_web::version_history::VersionEntry::SYSTEM_ACTOR)
            },
            quote! { ::core::option::Option::None::<&str> },
        )
    };

    let ledger_push = if ledgered {
        // #2319: an update or restore must not move the record to another tenant.
        let before_tenant = if let ("update" | "restore", Some(before)) = (op, before_expr) {
            quote! {
                ::core::option::Option::Some(
                    <#model_ident as ::autumn_web::ledger::LedgeredRecord>::ledger_tenant_id(&(#before)),
                )
            }
        } else {
            quote! { ::core::option::Option::None }
        };
        // #2326: a delete or restore writes no float. Check the reloaded row only
        // when the row was finite before the write.
        let before_write = match (op, before_expr) {
            ("delete", _) => Some(record_expr),
            ("restore", Some(before)) => Some(before),
            _ => None,
        };
        let check_non_finite = before_write.map_or_else(
            || quote! { true },
            |before| quote! { (#before).__autumn_ledger_non_finite_column().is_none() },
        );
        // #2326: a delete or restore is valid from the moment it is made.
        let model_valid_time = !matches!(op, "delete" | "restore");
        quote! {
            __lg_batch.push(::autumn_web::ledger::LedgerPending {
                tenant_id: <#model_ident as ::autumn_web::ledger::LedgeredRecord>::ledger_tenant_id(&(#record_expr)),
                before_tenant_id: #before_tenant,
                check_non_finite: #check_non_finite,
                model_valid_time: #model_valid_time,
            });
        }
    } else {
        quote! {}
    };

    quote! {
        {
            use ::autumn_web::version_history::VersionedRecord as _;
            __vh_batch.push(::autumn_web::version_history::VersionHistoryRow {
                tenant_id: (#record_expr).version_tenant_id(),
                record_id: (#record_expr).version_record_id(),
                op: #op_variant,
                actor: #actor_ts,
                request_id: #request_id_ts,
                changes_json: #changes_ts,
            });
            #ledger_push
        }
    }
}

/// Collect the rows of one bulk write and write them in batches (#3345).
///
/// `rows_loop` pushes each row with [`vh_collect_ts`]. Then the repository's
/// `__autumn_history_flush` ([`history_flush_method_ts`]) writes the batch.
/// Before, each row sent 5 statements.
pub(super) fn vh_batch_ts(
    with_ctx: bool,
    conn_ident: &TokenStream,
    rows_loop: &TokenStream,
) -> TokenStream {
    let ambient_actor = if with_ctx {
        quote! {}
    } else {
        quote! {
            let __vh_actor_scoped: ::core::option::Option<::autumn_web::auth::PrincipalId> =
                ::autumn_web::current::Current::actor();
        }
    };
    quote! {
        {
            #ambient_actor
            let mut __vh_batch: ::std::vec::Vec<::autumn_web::version_history::VersionHistoryRow<'_>> =
                ::std::vec::Vec::new();
            #[allow(unused_mut)]
            let mut __lg_batch: ::std::vec::Vec<::autumn_web::ledger::LedgerPending<'_>> =
                ::std::vec::Vec::new();
            #rows_loop
            Self::__autumn_history_flush(&mut *#conn_ident, __vh_batch, __lg_batch).await?;
        }
    }
}

/// The `__autumn_history_flush` method of a versioned repository (#3345).
///
/// Emitted one time for each repository, not at each bulk site, so the
/// expansion stays small. Writes the history rows in one batch, then the
/// ledger flush ([`ledger_flush_ts`]) when the repository is ledgered.
pub(super) fn history_flush_method_ts(config: &RepoConfig) -> TokenStream {
    if !config.versioned {
        return quote! {};
    }
    let table_name = &config.table_name;
    let ledger_flush = if config.ledgered {
        ledger_flush_ts(table_name, &quote! { conn }, &config.model_name)
    } else {
        quote! { let _ = __lg_batch; }
    };
    quote! {
        /// Write the history rows and ledger revisions of one bulk write.
        /// Generated; not a public API.
        #[doc(hidden)]
        pub async fn __autumn_history_flush(
            conn: &mut ::autumn_web::RuntimeConnection,
            __vh_batch: ::std::vec::Vec<::autumn_web::version_history::VersionHistoryRow<'_>>,
            __lg_batch: ::std::vec::Vec<::autumn_web::ledger::LedgerPending<'_>>,
        ) -> ::autumn_web::AutumnResult<()> {
            ::autumn_web::version_history::append_version_history_many(
                &mut *conn,
                #table_name,
                &__vh_batch,
            )
            .await?;
            #ledger_flush
            ::core::result::Result::Ok(())
        }
    }
}

/// The ledger half of [`vh_batch_ts`]: reload the written rows, run the model
/// checks of [`ledger_append_ts`] for each row, and append all revisions.
///
/// `__lg_batch[i]` belongs to `__vh_batch[i]`: [`vh_collect_ts`] pushes both.
pub(super) fn ledger_flush_ts(
    table_name_str: &str,
    conn_ident: &TokenStream,
    model_ident: &proc_macro2::Ident,
) -> TokenStream {
    let table_ident = format_ident!("{table_name_str}");
    quote! {
        if !__lg_batch.is_empty() {
            use ::autumn_web::reexports::diesel::prelude::*;
            // Named, not glob-aliased: the sync prelude also brings a `load`.
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            use ::autumn_web::version_history::VersionedRecord as _;
            // #2326: reload the rows as the write left them, after any trigger.
            let __lg_ids: ::std::vec::Vec<i64> = __vh_batch.iter().map(|__r| __r.record_id).collect();
            let mut __lg_rows: ::std::collections::HashMap<i64, #model_ident> =
                ::std::collections::HashMap::with_capacity(__lg_ids.len());
            for __lg_chunk in __lg_ids.chunks(::autumn_web::ledger::RELOAD_CHUNK) {
                let __lg_loaded: ::std::vec::Vec<#model_ident> = #table_ident::table
                    .filter(#table_ident::id.eq_any(__lg_chunk))
                    .select(#model_ident::as_select())
                    .load::<#model_ident>(&mut *#conn_ident)
                    .await
                    .map_err(::autumn_web::AutumnError::from)?;
                for __lg_row in __lg_loaded {
                    __lg_rows.insert(__lg_row.version_record_id(), __lg_row);
                }
            }
            let mut __lg_appends: ::std::vec::Vec<::autumn_web::ledger::LedgerAppend<'_>> =
                ::std::vec::Vec::with_capacity(__lg_batch.len());
            // The model checks of one row. On a failure, an earlier row's
            // chain guard still comes first, as in the per-row path.
            let mut __lg_failed: ::core::option::Option<::autumn_web::AutumnError> =
                ::core::option::Option::None;
            for (__vh_row, __lg_pending) in __vh_batch.iter().zip(&__lg_batch) {
                let __lg_checked: ::autumn_web::AutumnResult<::autumn_web::ledger::LedgerAppend<'_>> = (|| {
                    let __lg_record_id = __vh_row.record_id;
                    // A missing row would leave a stale snapshot. Refuse.
                    let ::core::option::Option::Some(__lg_row) = __lg_rows.get(&__lg_record_id) else {
                        return ::core::result::Result::Err(
                            ::autumn_web::AutumnError::internal_server_error(
                                ::autumn_web::ledger::LedgerError::ChainUnreadable {
                                    table: #table_name_str.to_string(),
                                    record_id: __lg_record_id,
                                    detail: "the row cannot be read back after the write".to_string(),
                                },
                            ),
                        );
                    };
                    if __lg_pending.check_non_finite {
                        ::autumn_web::ledger::refuse_non_finite(
                            #table_name_str,
                            __lg_record_id,
                            __lg_row.__autumn_ledger_non_finite_column(),
                        )?;
                    }
                    let __lg_tenant_id: ::core::option::Option<&str> = __lg_pending.tenant_id;
                    if let ::core::option::Option::Some(__lg_before) = __lg_pending.before_tenant_id {
                        ::autumn_web::ledger::refuse_tenant_change(
                            #table_name_str,
                            __lg_record_id,
                            __lg_before,
                            __lg_tenant_id,
                        )?;
                    }
                    // #2319: a trigger that rewrote `tenant_id` would split the chain.
                    ::autumn_web::ledger::refuse_tenant_change(
                        #table_name_str,
                        __lg_record_id,
                        __lg_tenant_id,
                        <#model_ident as ::autumn_web::ledger::LedgeredRecord>::ledger_tenant_id(__lg_row),
                    )?;
                    let mut __lg_snapshot: ::autumn_web::reexports::serde_json::Value =
                        __lg_row.__autumn_commit_hook_to_value()?;
                    // #2326: a model past schema version 1 records the version it wrote.
                    ::autumn_web::ledger::stamp_schema_version(
                        &mut __lg_snapshot,
                        <#model_ident as ::autumn_web::ledger::LedgeredRecord>::LEDGER_SCHEMA_VERSION,
                    );
                    let __lg_valid_from = if __lg_pending.model_valid_time {
                        <#model_ident as ::autumn_web::ledger::LedgeredRecord>::ledger_valid_from(__lg_row)
                    } else {
                        ::core::option::Option::None
                    };
                    ::core::result::Result::Ok(::autumn_web::ledger::LedgerAppend {
                        table_name: #table_name_str,
                        tenant_id: __lg_tenant_id,
                        record_id: __lg_record_id,
                        op: __vh_row.op,
                        actor: __vh_row.actor,
                        request_id: __vh_row.request_id,
                        snapshot: __lg_snapshot,
                        valid_from: __lg_valid_from,
                    })
                })();
                match __lg_checked {
                    ::core::result::Result::Ok(__lg_append) => __lg_appends.push(__lg_append),
                    ::core::result::Result::Err(__lg_error) => {
                        __lg_failed = ::core::option::Option::Some(__lg_error);
                        break;
                    }
                }
            }
            if let ::core::option::Option::Some(__lg_error) = __lg_failed {
                return ::core::result::Result::Err(
                    ::autumn_web::ledger::first_batch_error(&mut *#conn_ident, __lg_appends, __lg_error)
                        .await,
                );
            }
            ::autumn_web::ledger::append_revisions(&mut *#conn_ident, __lg_appends).await?;
        }
    }
}

/// The [`VersionOp`] variant path for one of the three op strings this macro
/// passes around (`"insert"`, `"update"`, `"delete"`).
///
/// [`VersionOp`]: autumn_web::version_history::VersionOp
pub(super) fn version_op_variant(op: &str) -> TokenStream {
    match op {
        "insert" => quote! { ::autumn_web::version_history::VersionOp::Insert },
        "delete" => quote! { ::autumn_web::version_history::VersionOp::Delete },
        _ => quote! { ::autumn_web::version_history::VersionOp::Update },
    }
}

/// Reload a ledgered row after its write and snapshot it (#2326, #2319).
///
/// A revision snapshots the state after its write, but no record a write path
/// holds shows it reliably. A delete holds its pre-delete load; an insert,
/// update or restore holds the statement's `RETURNING` row, which does not
/// show what an AFTER trigger changed. A trigger or a default may change any
/// column (#2326), `tenant_id` included, so reload the whole row. The reload is
/// one indexed lookup per ledgered write, in the transaction that already reads
/// the chain head. The bulk paths reload in batches: see [`ledger_flush_ts`].
///
/// Everything the revision takes from the row is read from this reload: the
/// snapshot, the tenant check, the non-finite check and the valid time.
///
/// Expands to an expression of the model's type.
pub(super) fn ledger_reload_after_write_ts(
    table_name_ts: &str,
    conn_ident: &TokenStream,
    model_ident: &proc_macro2::Ident,
) -> TokenStream {
    let table_ident = format_ident!("{table_name_ts}");
    quote! {
        {
            use ::autumn_web::reexports::diesel::prelude::*;
            // Named, not glob-aliased: the sync prelude also brings a
            // `first`, and only an explicit import shadows it.
            use ::autumn_web::reexports::diesel_async::RunQueryDsl;
            let __lg_after: ::core::option::Option<#model_ident> = #table_ident::table
                .find(__lg_record_id)
                .select(#model_ident::as_select())
                .first::<#model_ident>(&mut *#conn_ident)
                .await
                .optional()
                .map_err(::autumn_web::AutumnError::from)?;
            // A missing row would leave a stale snapshot. Refuse.
            let ::core::option::Option::Some(__lg_row) = __lg_after else {
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::internal_server_error(
                        ::autumn_web::ledger::LedgerError::ChainUnreadable {
                            table: #table_name_ts.to_string(),
                            record_id: __lg_record_id,
                            detail: "the row cannot be read back after the write".to_string(),
                        },
                    ),
                );
            };
            __lg_row
        }
    }
}

/// Generate the token stream that appends one `LedgerRevision` to
/// `_autumn_ledger_revisions` (issue #1699).
///
/// Emitted from [`vh_insert_ts`] inside the caller's already-open transaction,
/// so the revision and the row it describes commit together or not at all.
///
/// The append itself — the chain-state read, the #2323 high-water cross-checks,
/// the sequence allocation, the hash, and the two writes — lives in
/// `autumn_web::ledger::append_revision`, not here. None of it depends on the
/// model: `RuntimeConnection` is a concrete type alias and every bound value is
/// a primitive or a `serde_json::Value` the caller already built. Expanding all
/// of it at each of `vh_insert_ts`'s ~30 call sites (two `QueryableByName`
/// derives and a chain-state struct apiece) is what took a ledgered
/// repository's generated source from 72 KB to 508 KB.
///
/// What stays here is exactly what needs the model:
///
/// * the snapshot, taken through the model's durable per-field codec rather
///   than `serde_json::to_value` — `#[model]` stamps `#[serde(skip_serializing)]`
///   on `#[private]` and non-`admin_visible` `#[encrypted]` fields while leaving
///   `Deserialize` requiring them, so a serde snapshot would omit exactly the
///   columns as-of reconstruction then demands back, and every `ledger_as_of` on
///   such a model would fail. The same codec rewrites `#[encrypted]` columns as
///   recoverable ciphertext, so the ledger table never holds plaintext the model
///   chose to protect, and `__autumn_commit_hook_from_value` decrypts on the way
///   out;
/// * the typed `deleted_at` read-back on the delete path, which is a
///   `schema.rs`-checked diesel query against this model's own table;
/// * `LedgeredRecord::ledger_valid_from`, the model's valid-time source.
pub(super) fn ledger_append_ts(
    table_name_ts: &str,
    op: &str,
    record_expr: &TokenStream,
    before_expr: Option<&TokenStream>,
    conn_ident: &TokenStream,
    model_ident: &proc_macro2::Ident,
) -> TokenStream {
    let op_variant = version_op_variant(op);

    let reload_after_write = ledger_reload_after_write_ts(table_name_ts, conn_ident, model_ident);

    // #2326: a delete or restore is valid from the moment it is made. The record
    // still holds the old valid time. Reading it would back-date the revision.
    // `None` makes the append use the mutation instant.
    let valid_from_stmt = if matches!(op, "delete" | "restore") {
        quote! {
            let __lg_valid_from: ::core::option::Option<
                ::autumn_web::time::Timestamp,
            > = ::core::option::Option::None;
        }
    } else {
        quote! {
            let __lg_valid_from: ::core::option::Option<
                ::autumn_web::time::Timestamp,
            > = {
                use ::autumn_web::ledger::LedgeredRecord as _;
                <#model_ident as ::autumn_web::ledger::LedgeredRecord>::ledger_valid_from(&__lg_row)
            };
        }
    };

    // #2319: a chain belongs to one tenant. An update that moves the record
    // would split it, so refuse it. A restore gets the same check: a BEFORE
    // trigger can rewrite `tenant_id` into the `RETURNING` row itself, where
    // the reload below cannot see a difference. An AFTER trigger can rewrite
    // it on any write; the reload checks the row it left behind.
    let tenant_change_check = match (op, before_expr) {
        ("update" | "restore", Some(before)) => quote! {
            ::autumn_web::ledger::refuse_tenant_change(
                #table_name_ts,
                __lg_record_id,
                <#model_ident as ::autumn_web::ledger::LedgeredRecord>::ledger_tenant_id(&(#before)),
                __lg_tenant_id,
            )?;
        },
        _ => quote! {},
    };

    // #2326: refuse before the snapshot. The snapshot would turn NaN into `null`.
    // A delete or restore writes no float, so a legacy row that holds one can
    // still be deleted or restored. A trigger can still write one during them
    // (#2319): refuse when the row was finite before the write and is not now.
    let refuse = quote! {
        ::autumn_web::ledger::refuse_non_finite(
            #table_name_ts,
            __lg_record_id,
            __lg_row.__autumn_ledger_non_finite_column(),
        )?;
    };
    let before_write = match (op, before_expr) {
        // A delete's record is its pre-delete load.
        ("delete", _) => Some(record_expr),
        ("restore", Some(before)) => Some(before),
        _ => None,
    };
    let non_finite_check = match before_write {
        Some(before) => quote! {
            if (#before).__autumn_ledger_non_finite_column().is_none() {
                #refuse
            }
        },
        None => refuse,
    };

    quote! {
        {
            let __lg_record_id: i64 = {
                use ::autumn_web::version_history::VersionedRecord as _;
                (#record_expr).version_record_id()
            };
            // The row as the write left it, after any trigger ran.
            let __lg_row: #model_ident = #reload_after_write;
            #non_finite_check
            let __lg_tenant_id: ::core::option::Option<&str> =
                <#model_ident as ::autumn_web::ledger::LedgeredRecord>::ledger_tenant_id(&(#record_expr));
            #tenant_change_check
            // #2319: a trigger that rewrote `tenant_id` would split the chain.
            ::autumn_web::ledger::refuse_tenant_change(
                #table_name_ts,
                __lg_record_id,
                __lg_tenant_id,
                <#model_ident as ::autumn_web::ledger::LedgeredRecord>::ledger_tenant_id(&__lg_row),
            )?;
            let mut __lg_snapshot: ::autumn_web::reexports::serde_json::Value =
                __lg_row.__autumn_commit_hook_to_value()?;
            // #2326: a model past schema version 1 records the version it wrote.
            ::autumn_web::ledger::stamp_schema_version(
                &mut __lg_snapshot,
                <#model_ident as ::autumn_web::ledger::LedgeredRecord>::LEDGER_SCHEMA_VERSION,
            );
            #valid_from_stmt
            ::autumn_web::ledger::append_revision(
                &mut *#conn_ident,
                ::autumn_web::ledger::LedgerAppend {
                    table_name: #table_name_ts,
                    tenant_id: __lg_tenant_id,
                    record_id: __lg_record_id,
                    op: #op_variant,
                    // `vh_insert_ts`'s borrowed `&str` actor binding.
                    actor: __vh_actor,
                    request_id: __vh_request_id,
                    snapshot: __lg_snapshot,
                    valid_from: __lg_valid_from,
                },
            )
            .await?;
        }
    }
}

/// `#[validate(...)]` on the repository insert path (#2586).
///
/// `payload` is a `&New*` expression. Expands to a no-op for a payload type
/// that does not implement `validator::Validate` — a model with no
/// `#[validate]` columns, or a hand-written insert struct — so no repository
/// needs migrating.
///
/// Pass the borrow the caller already holds rather than adding one: `validator`
/// supplies a blanket `impl<T: Validate> Validate for &T`, so an extra `&` does
/// still validate, but only through that impl. The direct form does not depend
/// on it.
pub(super) fn maybe_validate_insert(payload: &TokenStream) -> TokenStream {
    quote! {
        {
            // Both traits must be in scope for autoref resolution to choose
            // between them; exactly one applies to any concrete payload type,
            // so the other is (correctly) unused.
            #[allow(unused_imports)]
            use ::autumn_web::validation::{
                MaybeValidateFallback as _, MaybeValidateViaValidator as _,
            };
            (&::autumn_web::validation::MaybeValidate(#payload)).autumn_maybe_validate()
        }
    }
}
