//! Parse the `#[repository(..)]` argument list into a `RepoConfig`.

use autumn_macros_support::naming::infer_table_name;
use proc_macro2::TokenStream;
use syn::parse::Parser as _;
use syn::{Ident, LitStr};

use super::config::{
    DependentAction, DependentSpec, McpExpose, PositionSpec, RepoConfig, RetentionSpec,
};

#[allow(clippy::too_many_lines)]
pub(super) fn parse_repo_args(attr: TokenStream) -> syn::Result<RepoConfig> {
    let mut model_name: Option<Ident> = None;
    let mut table_name: Option<String> = None;
    let mut hooks_type: Option<Ident> = None;
    let mut commit_hooks = false;
    let mut api_path: Option<String> = None;
    let mut mcp_expose: Option<McpExpose> = None;
    let mut grant: Option<syn::Path> = None;
    let mut mcp_span: Option<proc_macro2::Span> = None;
    let mut policy_type: Option<Ident> = None;
    let mut scope_type: Option<Ident> = None;
    let mut cursor_key: Option<String> = None;
    let mut cursor_key_type: Option<syn::Path> = None;
    let mut soft_delete = false;
    let mut tenant_scoped = false;
    let mut no_upsert_trait = false;
    let mut searchable = false;
    let mut versioned = false;
    let mut no_versioned_record_impl = false;
    let mut ledgered = false;
    let mut ledger_valid_time: Option<String> = None;
    let mut ledger_schema_version: Option<u32> = None;
    let mut ledger_upcast: Option<syn::Path> = None;
    let mut primary_reads = false;
    let mut boundary: Option<syn::Path> = None;
    let mut sharded = false;
    let mut broadcasts = false;
    let mut broadcast_topic: Option<String> = None;
    let mut broadcast_render: Option<syn::Path> = None;
    let mut broadcast_container: Option<String> = None;
    let mut dependents: Vec<DependentSpec> = Vec::new();
    let mut validate_on_update_fetch = false;
    let mut owner_column: Option<String> = None;
    let mut retention: Option<RetentionSpec> = None;
    let mut position: Option<PositionSpec> = None;
    let mut invalidates: Vec<syn::Path> = Vec::new();
    let mut acknowledge_stale: Option<String> = None;

    syn::meta::parser(|meta| {
        // #1716 keys are checked before the catch-all model_name case below.
        if meta.path.is_ident("invalidates") {
            // Parsed through an explicit `parenthesized!` rather than
            // `parse_nested_meta` so the EMPTY case reaches our own diagnostic
            // instead of syn's "expected nested attribute".
            let content;
            syn::parenthesized!(content in meta.input);
            let paths: syn::punctuated::Punctuated<syn::Path, syn::Token![,]> =
                content.parse_terminated(syn::Path::parse_mod_style, syn::Token![,])?;
            if paths.is_empty() {
                return Err(meta.error(
                    "`invalidates()` must name at least one #[cached] function, e.g. \
                     `invalidates(crate::views::recent_posts)`; omit it entirely if this \
                     repository's writes cannot strand a cached read",
                ));
            }
            invalidates.extend(paths);
            return Ok(());
        }
        if meta.path.is_ident("acknowledge_stale") {
            let value: LitStr = meta.value()?.parse()?;
            let reason = value.value();
            if reason.trim().is_empty() {
                return Err(syn::Error::new_spanned(
                    &value,
                    "`acknowledge_stale` requires a non-empty reason: it is the only record of \
                     why this repository's writes are allowed to strand a cached read",
                ));
            }
            acknowledge_stale = Some(reason);
            return Ok(());
        }

        // `hooks = Ident` must be checked before the catch-all model_name case,
        // otherwise "hooks" would be parsed as the model name.
        if meta.path.is_ident("hooks") {
            let value: Ident = meta.value()?.parse()?;
            hooks_type = Some(value);
            Ok(())
        } else if meta.path.is_ident("commit_hooks") {
            let value: syn::LitBool = meta.value()?.parse()?;
            commit_hooks = value.value;
            Ok(())
        } else if meta.path.is_ident("broadcasts") {
            let value: syn::LitBool = meta.value()?.parse()?;
            broadcasts = value.value;
            Ok(())
        } else if meta.path.is_ident("topic") {
            let value: LitStr = meta.value()?.parse()?;
            broadcast_topic = Some(value.value());
            Ok(())
        } else if meta.path.is_ident("render") {
            let value: syn::Path = meta.value()?.parse()?;
            broadcast_render = Some(value);
            Ok(())
        } else if meta.path.is_ident("container") {
            let value: LitStr = meta.value()?.parse()?;
            broadcast_container = Some(value.value());
            Ok(())
        } else if meta.path.is_ident("table") {
            let value: LitStr = meta.value()?.parse()?;
            table_name = Some(value.value());
            Ok(())
        } else if meta.path.is_ident("api") {
            feature_on(&meta, cfg!(feature = "api"), "api", "repository-api")?;
            let value: LitStr = meta.value()?.parse()?;
            api_path = Some(value.value());
            Ok(())
        } else if meta.path.is_ident("mcp") {
            if mcp_expose.is_some() {
                return Err(meta.error(
                    "duplicate `mcp` key: specify `mcp` or `mcp = \"read\"` exactly once \
                     (they don't compose — the last one would silently win)",
                ));
            }
            mcp_span = Some(meta.path.segments[0].ident.span());
            if meta.input.peek(syn::Token![=]) {
                let lit: syn::Lit = meta.value()?.parse()?;
                match &lit {
                    syn::Lit::Str(value) => match value.value().as_str() {
                        "read" => mcp_expose = Some(McpExpose::Read),
                        other => {
                            return Err(syn::Error::new(
                                value.span(),
                                format!(
                                    "unknown mcp mode `{other}`; expected bare `mcp` (expose \
                                     all five CRUD routes as MCP tools) or `mcp = \"read\"` \
                                     (list/get only)"
                                ),
                            ));
                        }
                    },
                    other => {
                        return Err(syn::Error::new(
                            // `mcp = false`/`true` is the natural guess coming from
                            // `#[api_doc(mcp = false)]`; name the forms that exist here.
                            other.span(),
                            "mcp takes no boolean: use bare `mcp` (expose all five CRUD \
                             routes as MCP tools), `mcp = \"read\"` (list/get only), or omit \
                             the key to keep MCP exposure off (the default)",
                        ));
                    }
                }
            } else {
                mcp_expose = Some(McpExpose::All);
            }
            Ok(())
        } else if meta.path.is_ident("grant") {
            if grant.is_some() {
                return Err(meta.error("duplicate `grant` key: a repository has one grant"));
            }
            grant = Some(meta.value()?.parse()?);
            Ok(())
        } else if meta.path.is_ident("policy") {
            let value: Ident = meta.value()?.parse()?;
            policy_type = Some(value);
            Ok(())
        } else if meta.path.is_ident("scope") {
            let value: Ident = meta.value()?.parse()?;
            scope_type = Some(value);
            Ok(())
        } else if meta.path.is_ident("owner") {
            // `owner = <column ident>` (issue #1841): opts the repository into
            // owner-scoped list/search codegen. The value is a bare column ident
            // (e.g. `user_id`, `author_id`) matching a `users` foreign key.
            let value: Ident = meta.value()?.parse()?;
            owner_column = Some(value.to_string());
            Ok(())
        } else if meta.path.is_ident("cursor_key") {
            let value: Ident = meta.value()?.parse()?;
            cursor_key = Some(value.to_string());
            Ok(())
        } else if meta.path.is_ident("cursor_key_type") {
            let value: syn::Path = meta.value()?.parse()?;
            cursor_key_type = Some(value);
            Ok(())
        } else if meta.path.is_ident("soft_delete") {
            soft_delete = true;
            Ok(())
        } else if meta.path.is_ident("tenant_scoped") {
            tenant_scoped = true;
            Ok(())
        } else if meta.path.is_ident("no_upsert_trait") {
            no_upsert_trait = true;
            Ok(())
        } else if meta.path.is_ident("searchable") {
            searchable = true;
            Ok(())
        } else if meta.path.is_ident("versioned") {
            let value: syn::LitBool = meta.value()?.parse()?;
            versioned = value.value;
            Ok(())
        } else if meta.path.is_ident("ledgered") {
            // `ledgered` (bare), `ledgered = true|false`, or
            // `ledgered(valid_time = "column")` (issue #1699).
            if meta.input.peek(syn::Token![=]) {
                let value: syn::LitBool = meta.value()?.parse()?;
                ledgered = value.value;
            } else {
                ledgered = true;
                if meta.input.peek(syn::token::Paren) {
                    meta.parse_nested_meta(|nested| {
                        if nested.path.is_ident("valid_time") {
                            let value: LitStr = nested.value()?.parse()?;
                            ledger_valid_time = Some(value.value());
                            Ok(())
                        } else if nested.path.is_ident("schema_version") {
                            let value: syn::LitInt = nested.value()?.parse()?;
                            ledger_schema_version = Some(value.base10_parse::<u32>()?);
                            Ok(())
                        } else if nested.path.is_ident("upcast") {
                            ledger_upcast = Some(nested.value()?.parse()?);
                            Ok(())
                        } else {
                            Err(nested.error(
                                "expected `valid_time = \"column\"`, `schema_version = N` or \
                                 `upcast = path` inside `ledgered(...)`",
                            ))
                        }
                    })?;
                }
            }
            Ok(())
        } else if meta.path.is_ident("no_versioned_record_impl") {
            no_versioned_record_impl = true;
            Ok(())
        } else if meta.path.is_ident("boundary") {
            boundary = Some(meta.value()?.parse()?);
            Ok(())
        } else if meta.path.is_ident("primary_reads") {
            primary_reads = true;
            Ok(())
        } else if meta.path.is_ident("sharded") {
            sharded = true;
            Ok(())
        } else if meta.path.is_ident("validate_on_update") {
            // `validate_on_update = fetch` (issue #1801): opt into merged-model
            // validation on the no-hooks blind update path. Only the bare ident
            // `fetch` is accepted as the value (it fetches the current row when
            // the blind path would otherwise skip the SELECT).
            let value: Ident = meta.value()?.parse()?;
            if value == "fetch" {
                validate_on_update_fetch = true;
                Ok(())
            } else {
                Err(syn::Error::new(
                    value.span(),
                    format!(
                        "unknown validate_on_update mode `{value}`; expected \
                         `validate_on_update = fetch`"
                    ),
                ))
            }
        } else if meta.path.is_ident("dependent") {
            // `dependent(ChildRepository, fk = "col", on_delete = <action>)`
            let mut child_repo: Option<syn::Path> = None;
            let mut fk: Option<String> = None;
            let mut action: Option<DependentAction> = None;
            meta.parse_nested_meta(|nested| {
                if nested.path.is_ident("fk") {
                    let value: LitStr = nested.value()?.parse()?;
                    fk = Some(value.value());
                    Ok(())
                } else if nested.path.is_ident("on_delete") || nested.path.is_ident("action") {
                    let value: Ident = nested.value()?.parse()?;
                    let parsed = match value.to_string().as_str() {
                        "destroy" => DependentAction::Destroy,
                        "delete_all" => DependentAction::DeleteAll,
                        "nullify" => DependentAction::Nullify,
                        "restrict" => DependentAction::Restrict,
                        other => {
                            return Err(syn::Error::new(
                                value.span(),
                                format!(
                                    "unknown dependent action `{other}`; expected one of \
                                     `destroy`, `delete_all`, `nullify`, `restrict`"
                                ),
                            ));
                        }
                    };
                    action = Some(parsed);
                    Ok(())
                } else if child_repo.is_none()
                    && (nested.input.peek(syn::Token![,]) || nested.input.is_empty())
                {
                    // The first bare path (no `= value`) is the child repository type.
                    child_repo = Some(nested.path);
                    Ok(())
                } else {
                    Err(nested.error(
                        "expected `dependent(ChildRepository, fk = \"column\", \
                         on_delete = destroy|delete_all|nullify|restrict)`",
                    ))
                }
            })?;
            let child_repo = child_repo.ok_or_else(|| {
                meta.error(
                    "dependent(...) requires a child repository type as its first argument, \
                     e.g. dependent(PgCommentRepository, fk = \"post_id\", on_delete = destroy)",
                )
            })?;
            let fk = fk.ok_or_else(|| {
                meta.error("dependent(...) requires `fk = \"<child_fk_column>\"`")
            })?;
            let action = action.ok_or_else(|| {
                meta.error(
                    "dependent(...) requires `on_delete = destroy|delete_all|nullify|restrict`",
                )
            })?;
            dependents.push(DependentSpec {
                child_repo,
                fk,
                action,
            });
            Ok(())
        } else if meta.path.is_ident("retention") {
            feature_on(&meta, cfg!(feature = "retention"), "retention", "repository-retention")?;
            // `retention(after = "30d", basis = created_at)` and/or
            // `retention(purge_deleted_after = "90d")`, plus optional
            // `batch_size = N` and `every = "..."` (#1342).
            //
            // Repeating the whole clause — `retention(after = "90d", basis =
            // created_at), retention(after = "7d", basis = created_at)` — once
            // silently overwrote `retention` with the second policy below, with no
            // error. `retention(...)` controls irreversible deletion, so this must
            // fail loudly at compile time, for the same reason a repeated key does.
            if retention.is_some() {
                return Err(meta.error(
                    "duplicate retention(...) clause: #[repository(...)] may declare at most \
                     one retention(...) policy",
                ));
            }
            let mut after: Option<String> = None;
            let mut basis: Option<Ident> = None;
            let mut purge_deleted_after: Option<String> = None;
            let mut batch_size: Option<u64> = None;
            let mut every: Option<String> = None;
            meta.parse_nested_meta(|nested| {
                // Each arm once just overwrote its `Option`, so a repeated key
                // silently kept the last value: `retention(after = "90d", after =
                // "7d", basis = created_at)` compiled and hard-deleted rows after
                // 7 days, not the intended 90. `retention(...)` controls
                // irreversible deletion, so a typo'd or twice-generated key must
                // fail loudly rather than pick whichever assignment ran last.
                if nested.path.is_ident("after") {
                    if after.is_some() {
                        return Err(nested.error("duplicate `after = \"...\"` in retention(...)"));
                    }
                    let value: LitStr = nested.value()?.parse()?;
                    after = Some(value.value());
                    Ok(())
                } else if nested.path.is_ident("basis") {
                    if basis.is_some() {
                        return Err(nested.error("duplicate `basis = <column>` in retention(...)"));
                    }
                    let value: Ident = nested.value()?.parse()?;
                    basis = Some(value);
                    Ok(())
                } else if nested.path.is_ident("purge_deleted_after") {
                    if purge_deleted_after.is_some() {
                        return Err(nested.error(
                            "duplicate `purge_deleted_after = \"...\"` in retention(...)",
                        ));
                    }
                    let value: LitStr = nested.value()?.parse()?;
                    purge_deleted_after = Some(value.value());
                    Ok(())
                } else if nested.path.is_ident("batch_size") {
                    if batch_size.is_some() {
                        return Err(
                            nested.error("duplicate `batch_size = N` in retention(...)")
                        );
                    }
                    let value: syn::LitInt = nested.value()?.parse()?;
                    batch_size = Some(value.base10_parse()?);
                    Ok(())
                } else if nested.path.is_ident("every") {
                    if every.is_some() {
                        return Err(nested.error("duplicate `every = \"...\"` in retention(...)"));
                    }
                    let value: LitStr = nested.value()?.parse()?;
                    every = Some(value.value());
                    Ok(())
                } else {
                    Err(nested.error(
                        "expected `after = \"...\"`, `basis = <column>`, \
                         `purge_deleted_after = \"...\"`, `batch_size = N`, or `every = \"...\"`",
                    ))
                }
            })?;
            if after.is_none() && purge_deleted_after.is_none() {
                return Err(meta.error(
                    "retention(...) requires `after = \"...\"` (with `basis = <column>`), \
                     `purge_deleted_after = \"...\"`, or both",
                ));
            }
            if after.is_some() && basis.is_none() {
                return Err(meta.error(
                    "retention(after = \"...\") requires `basis = <column>` — the timestamp \
                     column age is measured from, e.g. `basis = created_at`",
                ));
            }
            retention = Some(RetentionSpec {
                after,
                basis,
                purge_deleted_after,
                batch_size,
                every,
            });
            Ok(())
        } else if meta.path.is_ident("position") {
            feature_on(&meta, cfg!(feature = "position"), "position", "repository-position")?;
            // `position` (bare, column defaults to "position") or
            // `position(column = "...", scope = "...")` (issue #1358).
            if position.is_some() {
                return Err(meta.error(
                    "duplicate `position`/`position(...)`: #[repository(...)] may declare at \
                     most one",
                ));
            }
            let mut column: Option<String> = None;
            let mut scope: Option<String> = None;
            if meta.input.peek(syn::token::Paren) {
                meta.parse_nested_meta(|nested| {
                    if nested.path.is_ident("column") {
                        let value: LitStr = nested.value()?.parse()?;
                        column = Some(value.value());
                        Ok(())
                    } else if nested.path.is_ident("scope") {
                        let value: LitStr = nested.value()?.parse()?;
                        scope = Some(value.value());
                        Ok(())
                    } else {
                        Err(nested.error(
                            "expected `column = \"...\"` or `scope = \"...\"` inside \
                             `position(...)`",
                        ))
                    }
                })?;
            }
            position = Some(PositionSpec {
                column: column.unwrap_or_else(|| "position".to_owned()),
                scope,
            });
            Ok(())
        } else if model_name.is_none()
            && let Some(ident) = meta.path.get_ident()
        {
            model_name = Some(ident.clone());
            Ok(())
        } else {
            Err(meta.error(
                "expected model name, table = \"...\", hooks = Type, commit_hooks = true, api = \"/path\", mcp, mcp = \"read\", policy = Type, scope = Type, owner = column, cursor_key = field, cursor_key_type = Type, soft_delete, tenant_scoped, no_upsert_trait, searchable, versioned = true, no_versioned_record_impl, primary_reads, boundary = Type, sharded, validate_on_update = fetch, dependent(ChildRepository, fk = \"...\", on_delete = ...), retention(after = \"...\", basis = column, purge_deleted_after = \"...\", batch_size = N, every = \"...\"), position or position(column = \"...\", scope = \"...\"), broadcasts = true, topic = \"...\", render = fn, or container = \"...\"",
            ))
        }
    })
    .parse2(attr)?;

    let model = model_name.ok_or_else(|| {
        syn::Error::new(
            proc_macro2::Span::call_site(),
            "expected model name: #[repository(ModelName)]",
        )
    })?;
    if commit_hooks && hooks_type.is_none() && !broadcasts {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "commit_hooks = true requires hooks = Type",
        ));
    }
    if let Some(path) = &grant
        && mcp_expose.is_none()
    {
        return Err(syn::Error::new_spanned(
            path,
            "grant requires mcp: a grant governs the generated MCP tools, and no `mcp` key \
             exposes any",
        ));
    }
    if mcp_expose.is_some() && api_path.is_none() {
        return Err(syn::Error::new(
            mcp_span.unwrap_or_else(proc_macro2::Span::call_site),
            "mcp requires api = \"/path\": MCP tools are derived from the generated CRUD routes",
        ));
    }
    // Warden 2026-09-13: `owner = <column>` has no effect on the generated
    // `api = "..."` CRUD routes. It only emits opt-in `list_scoped`/
    // `search_page_scoped` repository methods for a hand-written handler to
    // call with an explicit owner id — the auto-generated `_api_list`,
    // `_api_get`, `_api_update` and `_api_delete` handlers never call them,
    // and always fall back to the plain, unscoped `page`/`find_by_id`/
    // `update`/`delete_by_id`. Only `policy = Type` actually gates the
    // single-record handlers: `policy_check_show`/`policy_check_update_pre`/
    // `policy_check_delete_pre` are each generated purely from `has_policy` —
    // there is no `scope`-driven equivalent for `_api_get`/`_api_update`/
    // `_api_delete`. `scope = Type` only ever filters the *list* endpoint's
    // SQL (`scope_list_body`'s `scope_type.is_some()` arm) — it is a
    // performance companion to a policy, never a substitute for one. So
    // `policy_type` must be present; `scope_type` may additionally be present
    // (for a cheaper SQL-level list filter) but never as its replacement. A
    // first cut of this fix accepted `scope` as an alternative to `policy`,
    // which left `_api_get`/`_api_update`/`_api_delete` fully unguarded for
    // `owner = <column>` + `api = "..."` + `scope = Type` with no `policy` —
    // caught in review (Codex, PR #2770) before merge.
    if api_path.is_some() && owner_column.is_some() && policy_type.is_none() {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "owner = <column> has no effect on the generated `api = \"...\"` CRUD routes: only \
             `policy = Type` gates `GET`/`PUT`/`DELETE <api>/{id}` (via can_show/can_update/\
             can_delete) and the list endpoint when no `scope` is set. `scope = Type` alone \
             is not enough — it only filters `GET <api>`'s SQL query and has no effect on the \
             single-record routes, which would stay fully open. Add `policy = Type` (referencing \
             `owner_id`/`ctx.user_id_i64()` from it), keeping `scope = Type` alongside it if you \
             want the list endpoint's cheaper SQL-level filter too, or drop `api = \"...\"` and \
             call the generated `list_scoped(owner_id, ..)` / `search_page_scoped(owner_id, ..)` \
             methods from your own hand-written, owner-checked routes instead",
        ));
    }
    if validate_on_update_fetch && no_upsert_trait {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "validate_on_update = fetch requires the generated update draft (from_patch), \
             which no_upsert_trait repositories do not have; remove one of the two",
        ));
    }
    if ledgered {
        // The ledger is version history promoted to queryable, hash-chained
        // state, so it rides the version-history write paths rather than adding
        // its own. Opting into `ledgered` opts into `versioned` by construction:
        // one marker, per the issue's first acceptance criterion.
        versioned = true;
        if !soft_delete {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "ledgered = true requires soft_delete: a hard DELETE erases the row the \
                 ledger reconstructs, so an as-of query would return state whose record \
                 no longer exists and `verify` could not tell erasure from tampering. Add \
                 `soft_delete` to #[repository(...)] — a ledgered delete records a revision \
                 and is undone with restore()",
            ));
        }
        if no_versioned_record_impl {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "ledgered = true is incompatible with no_versioned_record_impl: the ledger \
                 snapshots a record through the generated VersionedRecord impl, and a \
                 hand-written one is not guaranteed to serialize every column. Remove \
                 `no_versioned_record_impl`, or drop `ledgered = true`",
            ));
        }
    } else if ledger_valid_time.is_some()
        || ledger_schema_version.is_some()
        || ledger_upcast.is_some()
    {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "ledgered(...) options have no effect without the ledger; write \
             `ledgered(...)` rather than disabling `ledgered`",
        ));
    }
    // #2326: a version below 1 names no shape, and a hook for version 1 never runs.
    if ledger_schema_version == Some(0) {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "ledgered(schema_version = 0) is not a version: the first schema is version 1. \
             Use 2 or more after you rename or retype a snapshot field",
        ));
    }
    if ledger_upcast.is_some() && ledger_schema_version.unwrap_or(1) < 2 {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "ledgered(upcast = ...) needs `schema_version = 2` or more. The hook converts \
             a snapshot older than the current version. Nothing is older than version 1",
        ));
    }
    if let Some(spec) = &retention {
        if spec.purge_deleted_after.is_some() && !soft_delete {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(purge_deleted_after = \"...\") requires soft_delete: there is no \
                 deleted_at column to purge against without it. Add `soft_delete` to \
                 #[repository(...)], or use retention(after = \"...\", basis = <column>) for a \
                 hard-delete policy instead",
            ));
        }
        if soft_delete
            && spec.after.is_some()
            && spec
                .basis
                .as_ref()
                .is_some_and(|basis| basis == "deleted_at")
        {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(after = \"...\", basis = deleted_at) on a soft_delete repository \
                 silently sweeps nothing forever: the age branch's query always combines \
                 `basis < cutoff` with the generated `deleted_at IS NULL` filter, and SQL's \
                 NULL semantics mean no row ever satisfies both at once. Use a different \
                 column for `basis` (e.g. created_at, updated_at, or last_seen_at) — \
                 `purge_deleted_after` is what ages out already-soft-deleted rows by \
                 `deleted_at`",
            ));
        }
        if sharded {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(...) does not support sharded repositories yet: a sweep would only \
                 reach the pool it happens to be given, silently skipping every other shard. \
                 Remove `sharded`, or sweep each shard's table by hand for now",
            ));
        }
        if !dependents.is_empty() {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(...) does not support dependent(...) yet: the sweep mutates rows \
                 directly and does not run the cascade-aware delete path dependent(...) \
                 generates, so a hard-delete sweep could orphan children (or silently ignore \
                 an on_delete = restrict rule) and a soft-delete sweep would leave active \
                 children attached to a swept parent. Remove `dependent(...)`, or call \
                 delete_many(ids)/delete_by_id(id) yourself from a hand-written #[scheduled] \
                 sweep for now",
            ));
        }
        if spec.batch_size == Some(0) {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(batch_size = 0) would select zero rows every run and disable the \
                 sweep permanently while still reporting success; remove `batch_size` for the \
                 default, or set it to a positive number",
            ));
        }
        if spec.batch_size.is_some_and(|n| n > i64::MAX as u64) {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(batch_size = ...) must fit in a Postgres LIMIT (at most i64::MAX); \
                 a larger value wraps to a negative LIMIT and every sweep query fails",
            ));
        }
        if versioned {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(...) does not support versioned = true yet: the sweep mutates rows \
                 directly and does not run the version-history-writing delete path \
                 delete_by_id/delete_many use, so a swept row would disappear with no audit \
                 record. Remove `versioned = true`, or call delete_many(ids)/delete_by_id(id) \
                 yourself from a hand-written #[scheduled] sweep for now",
            ));
        }
        if hooks_type.is_some() {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(...) does not support hooks = Type yet: the sweep mutates rows \
                 directly and does not run the hook-aware delete path delete_by_id/delete_many \
                 use, so a before_delete hook that rejects deletion (e.g. a published-record \
                 guard) cannot protect a row from the scheduled sweep, and post-delete side \
                 effects never run. Remove `hooks = Type`, or call \
                 delete_many(ids)/delete_by_id(id) yourself from a hand-written #[scheduled] \
                 sweep for now",
            ));
        }
        if broadcasts {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(...) does not support broadcasts = true yet: the sweep mutates rows \
                 directly and does not run the inline delete broadcast the scaffolded-live \
                 delete path emits, so realtime subscribers would keep a stale record after a \
                 swept row is gone. Remove `broadcasts = true`, or call \
                 delete_many(ids)/delete_by_id(id) yourself from a hand-written #[scheduled] \
                 sweep for now",
            ));
        }
        if position.is_some() {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "retention(...) does not support position(...) yet: the sweep batches up to \
                 `batch_size` rows into one DELETE/UPDATE statement, and each swept row's \
                 compaction trigger only sees its own pre-statement OLD position — several \
                 swept rows from the same scope in one sweep statement can leave a gap in the \
                 ordered sequence (#2240, same root cause already fixed for \
                 delete_many/update_many by forcing chunk size 1). Remove `position(...)`, or \
                 age rows out of the ordered list yourself via delete_many(ids) (already \
                 single-row-chunked for position tables) from a hand-written #[scheduled] \
                 sweep for now",
            ));
        }
    }
    if position.is_some() {
        // Scoped down for this slice (issue #1358), mirroring retention(...)'s
        // own incompatibility list above: the generated `move_*` methods open
        // their own plain transaction and do not run the tenant/shard/version/
        // hooks machinery those options add to the *generated CRUD* paths, so
        // combining them would silently skip that machinery for a move rather
        // than actually supporting it. `dependent(...)` is not on that list: a
        // move never deletes a row, so there is no cascade to skip (#2427).
        if sharded {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "position(...) does not support sharded repositories yet: a move only reaches \
                 the pool it happens to be given. Remove `sharded`, or reorder within a single \
                 shard's table by hand for now",
            ));
        }
        if tenant_scoped {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "position(...) does not support tenant_scoped repositories yet: the generated \
                 `move_*` methods do not add the tenant filter, so a move could read or shift \
                 another tenant's rows. Remove `tenant_scoped`, or scope the ordering to a \
                 tenant-owned parent column instead (`position(scope = \"...\")`) for now",
            ));
        }
        if versioned {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "position(...) does not support versioned = true yet: a move does not write a \
                 version-history entry the way delete_by_id/update do. Remove \
                 `versioned = true`, or treat position moves as unaudited for now",
            ));
        }
    }
    if boundary.is_some() && sharded {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "`boundary` cannot be combined with `sharded`: a shard has its own pool, \
             and a boundary role pool is for the one primary database. Remove one",
        ));
    }
    // A replica connects as the owner, so a boundary repository reads on its
    // role pool.
    let primary_reads = primary_reads || boundary.is_some();
    let table = table_name.unwrap_or_else(|| infer_table_name(&model));
    let generated_internal_hooks = false;

    Ok(RepoConfig {
        model_name: model,
        table_name: table,
        hooks_type,
        commit_hooks,
        api_path,
        mcp_expose,
        grant,
        policy_type,
        scope_type,
        cursor_key,
        cursor_key_type,
        soft_delete,
        tenant_scoped,
        no_upsert_trait,
        searchable,
        versioned,
        no_versioned_record_impl,
        ledgered,
        ledger_valid_time,
        ledger_schema_version: ledger_schema_version.unwrap_or(1),
        ledger_upcast,
        primary_reads,
        boundary,
        sharded,
        broadcasts,
        broadcast_topic,
        broadcast_render,
        broadcast_container,
        generated_internal_hooks,
        dependents,
        validate_on_update_fetch,
        owner_column,
        retention,
        position,
        invalidates,
        acknowledge_stale,
        declared_invalidation_edges: false,
    })
}

/// Refuse a key whose cargo feature this build left out.
///
/// `enabled` is `cfg!(feature = "<feature>")` of this crate. `gate` is the
/// autumn-web feature that turns it on.
pub(super) fn feature_on(
    meta: &syn::meta::ParseNestedMeta<'_>,
    enabled: bool,
    key: &str,
    gate: &str,
) -> syn::Result<()> {
    if enabled {
        Ok(())
    } else {
        Err(meta.error(feature_off_message(key, gate)))
    }
}

/// The error for a key whose cargo feature this build left out.
pub(super) fn feature_off_message(key: &str, gate: &str) -> String {
    format!(
        "the `{key}` key needs autumn-web's `{gate}` feature. It is on by default. A build \
         with `default-features = false` must list it."
    )
}
