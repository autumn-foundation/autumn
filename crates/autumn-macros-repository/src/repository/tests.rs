#![allow(clippy::wildcard_imports)]

use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use syn::ItemTrait;

use super::coherence::*;
use super::config::*;
use super::derived::*;
use super::history::*;
use super::naming::*;
use super::parse::*;
use super::*;

#[test]
fn parse_find_by_single_field() {
    let q = parse_query_name("find_by_title").unwrap();
    assert_eq!(q.prefix, "find");
    assert_eq!(q.fields, vec!["title"]);
}

#[test]
fn parse_find_by_two_fields() {
    let q = parse_query_name("find_by_title_and_published").unwrap();
    assert_eq!(q.prefix, "find");
    assert_eq!(q.fields, vec!["title", "published"]);
    assert_eq!(q.combinator, "and");
}

#[test]
fn parse_count_by() {
    let q = parse_query_name("count_by_published").unwrap();
    assert_eq!(q.prefix, "count");
    assert_eq!(q.fields, vec!["published"]);
}

#[test]
fn parse_delete_by() {
    let q = parse_query_name("delete_by_published").unwrap();
    assert_eq!(q.prefix, "delete");
}

#[test]
fn parse_exists_by() {
    let q = parse_query_name("exists_by_title").unwrap();
    assert_eq!(q.prefix, "exists");
}

#[test]
fn parse_unknown_returns_none() {
    assert!(parse_query_name("save").is_none());
    assert!(parse_query_name("custom_method").is_none());
}

#[test]
fn mixed_and_or_returns_none() {
    assert!(parse_query_name("find_by_a_and_b_or_c").is_none());
}

// ── #1716: cache-coherence mutation surface ──────────────────────

#[test]
fn parse_repo_args_parses_trait_level_invalidates() {
    let attr: TokenStream = quote! { Post, invalidates(crate::views::recent_posts, home::sidebar) };
    let config = parse_repo_args(attr).unwrap();
    let rendered: Vec<String> = config
        .invalidates
        .iter()
        .map(|p| quote!(#p).to_string().replace(' ', ""))
        .collect();
    assert_eq!(
        rendered,
        vec!["crate::views::recent_posts", "home::sidebar"]
    );
}

// ── #2429: version-history codegen hands over owned values ───────

/// Render `vh_insert_ts` for one op with a whitespace-normalized body, so
/// the assertions below read like the code they are checking.
fn vh_tokens(op: &str) -> String {
    let record_expr = quote! { __rec };
    let before_expr = quote! { __before };
    let conn_ident = quote! { conn };
    let model_ident: proc_macro2::Ident = syn::parse_quote!(Post);
    vh_insert_ts(
        "posts",
        op,
        false,
        &record_expr,
        Some(&before_expr),
        &conn_ident,
        &model_ident,
        false,
    )
    .to_string()
    .replace(' ', "")
}

#[test]
fn vh_codegen_moves_the_disposable_value_into_compute_insert_changes() {
    let ts = vh_tokens("insert");
    assert!(
        ts.contains("compute_insert_changes_owned(__vh_json,"),
        "insert codegen must move `__vh_json` into the owned entry point: {ts}"
    );
    assert!(
        !ts.contains("compute_insert_changes(&__vh_json"),
        "insert codegen must not keep borrowing `__vh_json`: {ts}"
    );
}

#[test]
fn vh_codegen_moves_the_disposable_value_into_compute_delete_changes() {
    let ts = vh_tokens("delete");
    assert!(
        ts.contains("compute_delete_changes_owned(__vh_json,"),
        "delete codegen must move `__vh_json` into the owned entry point: {ts}"
    );
    assert!(
        !ts.contains("compute_delete_changes(&__vh_json"),
        "delete codegen must not keep borrowing `__vh_json`: {ts}"
    );
}

#[test]
fn vh_codegen_moves_both_disposable_values_into_compute_diff() {
    let ts = vh_tokens("update");
    assert!(
        ts.contains("compute_diff_owned(__vh_before_json,__vh_after_json,"),
        "update codegen must move both values into the owned entry point: {ts}"
    );
    assert!(
        !ts.contains("compute_diff(&__vh_before_json"),
        "update codegen must not keep borrowing the before/after values: {ts}"
    );
}

#[test]
fn vh_codegen_still_serializes_each_record_exactly_once() {
    // Moving the value into the diff must not tempt a second
    // `version_column_values()` call: that would double the serialization
    // cost the change is meant to reduce, and — for a model whose
    // serialization is not pure — could record a different snapshot than
    // the one that was written.
    for (op, expected) in [("insert", 1), ("delete", 1), ("update", 2)] {
        let ts = vh_tokens(op);
        assert_eq!(
            ts.matches("version_column_values()").count(),
            expected,
            "{op} codegen must call version_column_values() {expected}x: {ts}"
        );
    }
}

#[test]
fn parse_repo_args_invalidates_defaults_empty() {
    let config = parse_repo_args(quote! { Post }).unwrap();
    assert!(config.invalidates.is_empty());
    assert!(config.acknowledge_stale.is_none());
}

#[test]
fn parse_repo_args_rejects_empty_invalidates() {
    assert!(parse_repo_args(quote! { Post, invalidates() }).is_err());
}

#[test]
fn parse_repo_args_acknowledge_stale_requires_a_reason() {
    let ok = parse_repo_args(quote! { Post, acknowledge_stale = "seed-only writes" }).unwrap();
    assert_eq!(ok.acknowledge_stale.as_deref(), Some("seed-only writes"));
    assert!(parse_repo_args(quote! { Post, acknowledge_stale = "" }).is_err());
    assert!(parse_repo_args(quote! { Post, acknowledge_stale = "  " }).is_err());
}

#[test]
fn write_methods_cover_the_always_generated_crud_surface() {
    let config = parse_repo_args(quote! { Post }).unwrap();
    let trait_def: ItemTrait = syn::parse_quote! { pub trait PostRepository {} };
    let names = write_method_names(&config, &trait_def);
    for expected in [
        "save",
        "update",
        "delete_by_id",
        "save_many",
        "save_many_skip_invalid",
        "update_many",
        "delete_many",
        "upsert_many",
    ] {
        assert!(
            names.contains(&expected.to_string()),
            "missing {expected} in {names:?}"
        );
    }
    assert!(!names.contains(&"restore".to_string()));
    assert!(!names.contains(&"find_all".to_string()));
}

#[test]
fn write_methods_include_soft_delete_and_derived_deletes() {
    let config = parse_repo_args(quote! { Post, soft_delete }).unwrap();
    let trait_def: ItemTrait = syn::parse_quote! {
        pub trait PostRepository {
            async fn find_by_title(&self, title: &str) -> Vec<Post>;
            async fn delete_by_author_id(&self, author_id: i64) -> ();
        }
    };
    let names = write_method_names(&config, &trait_def);
    assert!(names.contains(&"restore".to_string()));
    assert!(names.contains(&"purge".to_string()));
    assert!(names.contains(&"delete_by_author_id".to_string()));
    assert!(!names.contains(&"find_by_title".to_string()));
}

#[test]
fn write_methods_exclude_purge_on_a_ledgered_repository() {
    // A ledgered repository never generates `purge`: a hard DELETE would
    // erase the row the ledger reconstructs.
    let config = parse_repo_args(quote! { Post, soft_delete, ledgered, versioned = true }).unwrap();
    let trait_def: ItemTrait = syn::parse_quote! { pub trait PostRepository {} };
    let names = write_method_names(&config, &trait_def);
    assert!(names.contains(&"restore".to_string()));
    assert!(!names.contains(&"purge".to_string()));
}

#[cfg(feature = "position")]
#[test]
fn write_methods_include_position_moves_when_declared() {
    let config = parse_repo_args(quote! { Post, position }).unwrap();
    let trait_def: ItemTrait = syn::parse_quote! { pub trait PostRepository {} };
    let names = write_method_names(&config, &trait_def);
    assert!(names.contains(&"move_to".to_string()));
    assert!(names.contains(&"move_up".to_string()));
}

#[test]
fn method_level_invalidates_is_read_off_the_trait() {
    let trait_def: ItemTrait = syn::parse_quote! {
        pub trait PostRepository {
            #[invalidates(crate::views::recent_posts)]
            async fn delete_by_author_id(&self, author_id: i64) -> ();
        }
    };
    let overrides = parse_method_coherence_attrs(&trait_def).unwrap();
    let entry = overrides.get("delete_by_author_id").unwrap();
    assert_eq!(entry.invalidates.len(), 1);
    assert!(entry.acknowledge_stale.is_none());
}

#[test]
fn method_level_acknowledge_stale_requires_a_reason() {
    let bad: ItemTrait = syn::parse_quote! {
        pub trait PostRepository {
            #[acknowledge_stale(reason = "")]
            async fn delete_by_author_id(&self, author_id: i64) -> ();
        }
    };
    assert!(parse_method_coherence_attrs(&bad).is_err());

    let good: ItemTrait = syn::parse_quote! {
        pub trait PostRepository {
            #[acknowledge_stale(reason = "admin-only backfill")]
            async fn delete_by_author_id(&self, author_id: i64) -> ();
        }
    };
    let overrides = parse_method_coherence_attrs(&good).unwrap();
    assert_eq!(
        overrides
            .get("delete_by_author_id")
            .unwrap()
            .acknowledge_stale
            .as_deref(),
        Some("admin-only backfill")
    );
}

#[test]
fn repository_registers_a_mutation_descriptor_per_write_method() {
    let out = repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(out.contains("MutationDescriptor"), "{out}");
    assert!(out.contains("method : \"save\""), "{out}");
    assert!(out.contains("method : \"delete_by_id\""), "{out}");
    assert!(out.contains("repository : \"PostRepository\""), "{out}");
    assert!(out.contains("table : \"posts\""), "{out}");
    // A read must never be registered as a mutation.
    assert!(!out.contains("method : \"find_all\""), "{out}");
}

#[test]
fn repository_wires_declared_invalidation_edges_into_every_write() {
    let out = repository_macro(
        quote! { Post, invalidates(crate::views::recent_posts) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        out.contains("crate :: views :: __AUTUMN_CACHE_READ_ID__recent_posts"),
        "the edge must resolve to the cached read's own id constant: {out}"
    );
    assert!(
        out.contains("invalidate_declared_caches"),
        "a declared edge must come with a callable invalidator: {out}"
    );
    assert!(
        out.contains(
            "invalidate_namespace (crate :: views :: __AUTUMN_CACHE_READ_ID__recent_posts)"
        ),
        "the invalidator must resolve through the same id constant, so a mistyped edge \
         yields ONE error naming the user's own path: {out}"
    );
}

// ── #3056: commit-bound invalidation ─────────────────────────────

/// The body tokens of each method in `impl {trait} for Pg{trait}`.
fn trait_impl_method_bodies(
    generated: &TokenStream,
    trait_name: &str,
) -> std::collections::HashMap<String, String> {
    let file: syn::File = syn::parse2(generated.clone()).expect("generated code parses");
    let mut bodies = std::collections::HashMap::new();
    for item in file.items {
        let syn::Item::Impl(item_impl) = item else {
            continue;
        };
        let is_trait_impl = item_impl
            .trait_
            .as_ref()
            .and_then(|(path, _)| path.segments.last())
            .is_some_and(|seg| seg.ident == trait_name);
        if !is_trait_impl {
            continue;
        }
        for impl_item in item_impl.items {
            if let syn::ImplItem::Fn(method) = impl_item {
                bodies.insert(
                    method.sig.ident.to_string(),
                    method.block.to_token_stream().to_string(),
                );
            }
        }
    }
    bodies
}

#[test]
fn every_write_invalidates_declared_reads_after_commit() {
    let attr = quote! { Post, invalidates(crate::views::recent_posts) };
    let item = quote! {
        pub trait PostRepository {
            fn delete_by_author_id(author_id: i64) -> ();
        }
    };
    let config = parse_repo_args(attr.clone()).expect("args");
    let trait_def: ItemTrait = syn::parse2(item.clone()).expect("trait");
    let writes = write_method_names(&config, &trait_def);
    assert!(writes.contains(&"delete_by_author_id".to_owned()));

    let bodies = trait_impl_method_bodies(&repository_macro(attr, item), "PostRepository");
    for write in &writes {
        let body = bodies
            .get(write)
            .unwrap_or_else(|| panic!("`{write}` must be in the trait impl"));
        assert!(
            body.contains("__autumn_invalidate_after_commit"),
            "`{write}` must invalidate after it commits: {body}"
        );
    }
    for read in ["find_by_id", "find_all", "count", "exists_by_id"] {
        let body = bodies.get(read).expect("read method");
        assert!(
            !body.contains("__autumn_invalidate_after_commit"),
            "a read (`{read}`) must not invalidate: {body}"
        );
    }
}

#[test]
fn the_invalidation_runs_after_the_body_on_ok_and_err() {
    // A write can commit and then fail in an `after_*` hook, so the
    // invalidation must not depend on `Ok`.
    let bodies = trait_impl_method_bodies(
        &repository_macro(
            quote! { Post, invalidates(crate::views::recent_posts) },
            quote! { pub trait PostRepository {} },
        ),
        "PostRepository",
    );
    let save = bodies.get("save").expect("save");
    let guard = save
        .find("InvalidateAfterWrite :: new")
        .expect("a guard is armed before the body");
    let body = save
        .find("let __autumn_write_result")
        .expect("the body runs");
    let run = save
        .find("__autumn_invalidation . run () . await")
        .expect("the invalidation runs after the body");
    assert!(guard < body && body < run, "{save}");
    assert!(
        !save.contains("is_ok ()"),
        "it must not depend on Ok: {save}"
    );
}

#[test]
fn each_after_hook_runs_after_a_flush_of_its_commit() {
    // Codex review on #3137: an `after_*` hook runs after the commit, so it
    // must not see, or let other readers see, the cached pre-commit value.
    for (attr, has_hooks) in [
        (
            quote! { Post, invalidates(crate::views::recent_posts) },
            false,
        ),
        (
            quote! { Post, hooks = PostHooks, invalidates(crate::views::recent_posts) },
            true,
        ),
        (
            quote! {
                Post,
                hooks = PostHooks,
                commit_hooks = true,
                invalidates(crate::views::recent_posts)
            },
            true,
        ),
    ] {
        let item = quote! { pub trait PostRepository {} };
        let config = parse_repo_args(attr.clone()).expect("args");
        let trait_def: ItemTrait = syn::parse2(item.clone()).expect("trait");
        let writes = write_method_names(&config, &trait_def);
        let bodies = trait_impl_method_bodies(&repository_macro(attr, item), "PostRepository");
        let mut hooked = 0;
        for write in &writes {
            let body = &bodies[write];
            let hooks = body.matches("self . hooks . after_create (").count()
                + body.matches("self . hooks . after_update (").count();
            let flushed = body
                .matches("__autumn_invalidation . flush () . await ; self . hooks . after_")
                .count();
            assert_eq!(
                hooks, flushed,
                "`{write}`: flush before each after hook: {body}"
            );
            assert!(
                !body.contains(
                    "__autumn_invalidation . committed () ; let _ = __autumn_invalidation . run"
                ) && !body.contains("__autumn_invalidation . committed () ; if"),
                "`{write}`: every commit and hook must reach the guard: {body}"
            );
            if hooks > 0 {
                hooked += 1;
                assert!(
                    body.contains("__autumn_invalidation . committed ()"),
                    "`{write}`: each commit must mark the guard: {body}"
                );
            }
        }
        if !has_hooks {
            assert_eq!(hooked, 0, "no hooks, no hook calls");
            continue;
        }
        for write in ["save", "update", "save_many", "update_many"] {
            assert!(
                bodies[write].contains("flush () . await ; self . hooks . after_"),
                "`{write}` must flush before its after hook: {}",
                bodies[write]
            );
        }
        assert!(hooked >= 4);
    }
}

#[cfg(feature = "retention")]
#[test]
fn the_retention_sweep_invalidates_when_it_deletes_rows() {
    let out = repository_macro(
        quote! {
            Post,
            soft_delete,
            invalidates(crate::views::recent_posts),
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let sweep = generated_fn(&out, "pub async fn __autumn_retention_sweep");
    assert!(
        sweep.contains("__autumn_invalidate_after_commit"),
        "a sweep commits deletes, so it must invalidate: {sweep}"
    );
    assert!(
        sweep.contains("report . rows_swept == 0") && sweep.contains("disarm ()"),
        "a sweep that deleted nothing must not invalidate: {sweep}"
    );
    let dry_run = generated_fn(&out, "pub fn __autumn_retention_dry_run");
    assert!(
        !dry_run.contains("__autumn_invalidate_after_commit"),
        "a dry run writes nothing: {dry_run}"
    );
}

#[test]
fn with_lock_and_find_or_create_also_invalidate() {
    let out = repository_macro(
        quote! { Post, invalidates(crate::views::recent_posts) },
        quote! {
            pub trait PostRepository {
                fn find_or_create_by_title(&self, title: String, new: &NewPost);
            }
        },
    )
    .to_string();
    let find_or_create = generated_fn(&out, "pub async fn find_or_create_by_title");
    assert!(
        find_or_create.contains("__autumn_invalidate_after_commit"),
        "{find_or_create}"
    );
    assert!(
        find_or_create.contains("Ok ((_ , false))") && find_or_create.contains("disarm ()"),
        "a find that wrote nothing must not invalidate: {find_or_create}"
    );
    let with_lock = generated_fn(&out, "pub async fn with_lock");
    assert!(
        with_lock.contains("__autumn_invalidate_after_commit"),
        "{with_lock}"
    );
}

#[test]
fn a_repository_with_no_edges_adds_no_after_commit_invalidation() {
    let out = repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(!out.contains("__autumn_invalidate_after_commit"), "{out}");
    assert!(!out.contains("invalidate_declared_caches_async"), "{out}");
}

#[test]
fn a_declared_edge_also_gets_an_async_invalidator() {
    let out = repository_macro(
        quote! { Post, invalidates(crate::views::recent_posts) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        out.contains("pub async fn invalidate_declared_caches_async"),
        "{out}"
    );
    assert!(
        out.contains(
            "invalidate_namespace_async (crate :: views :: __AUTUMN_CACHE_READ_ID__recent_posts)"
        ),
        "{out}"
    );
}

#[test]
fn durable_commit_hook_runners_invalidate_without_failing_the_row() {
    let out = repository_macro(
        quote! {
            Post,
            hooks = PostHooks,
            commit_hooks = true,
            invalidates(crate::views::recent_posts)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let runners = section_between(
        &out,
        "fn __autumn_register_repository_commit_hooks",
        "inventory :: submit",
    );
    assert_eq!(
        runners.matches("invalidate_declared_caches_async").count(),
        3,
        "the create, update and delete runners must each invalidate: {runners}"
    );
    assert!(
        runners.contains("let _ = Self :: invalidate_declared_caches_async () . await"),
        "a cache outage must not fail the row and dead-letter user hooks: {runners}"
    );
    let first_invalidation = runners
        .find("invalidate_declared_caches_async")
        .expect("invalidation");
    let first_hook = runners.find("after_create_commit").expect("hook");
    assert!(
        first_invalidation < first_hook,
        "the cache is fresh before the user's hook runs: {runners}"
    );
}

#[test]
fn a_method_level_edge_also_reaches_the_invalidator() {
    // An edge that discharges the gate but has no callable counterpart is
    // exactly the paperwork this feature exists to prevent.
    let out = repository_macro(
        quote! { Post },
        quote! {
            pub trait PostRepository {
                #[invalidates(crate::views::by_author)]
                async fn delete_by_author_id(&self, author_id: i64) -> ();
            }
        },
    )
    .to_string();
    assert!(
        out.contains("invalidate_namespace (crate :: views :: __AUTUMN_CACHE_READ_ID__by_author)"),
        "{out}"
    );
}

#[test]
fn a_coherence_attribute_on_a_non_write_method_is_an_error() {
    // The trait is regenerated from scratch, so an attribute the macro does
    // not consume would vanish without a trace.
    let out = repository_macro(
        quote! { Post },
        quote! {
            pub trait PostRepository {
                #[invalidates(crate::views::by_author)]
                async fn find_by_author_id(&self, author_id: i64) -> Vec<Post>;
            }
        },
    )
    .to_string();
    assert!(out.contains("compile_error"), "{out}");
    assert!(out.contains("is not a write method"), "{out}");
}

#[test]
fn the_invalidator_is_must_use() {
    let out = repository_macro(
        quote! { Post, invalidates(crate::views::recent_posts) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(out.contains("must_use"), "{out}");
}

#[test]
fn write_methods_drop_upsert_many_when_it_is_not_generated() {
    // Mirrors `upsert_many_trait_method`'s own condition; a name listed here
    // but never generated would put a phantom mutation in the manifest.
    let trait_def: ItemTrait = syn::parse_quote! { pub trait PostRepository {} };
    let hooked = parse_repo_args(quote! { Post, hooks = PostHooks }).unwrap();
    assert!(!write_method_names(&hooked, &trait_def).contains(&"upsert_many".to_string()));
    let no_upsert = parse_repo_args(quote! { Post, no_upsert_trait }).unwrap();
    assert!(!write_method_names(&no_upsert, &trait_def).contains(&"upsert_many".to_string()));
}

#[test]
fn trait_level_and_method_level_edges_union_rather_than_replace() {
    let out = repository_macro(
        quote! { Post, invalidates(crate::views::recent_posts) },
        quote! {
            pub trait PostRepository {
                #[invalidates(crate::views::by_author)]
                async fn delete_by_author_id(&self, author_id: i64) -> ();
            }
        },
    )
    .to_string();
    // The annotated method carries BOTH edges...
    assert!(
        out.contains(
            "method : \"delete_by_author_id\" , model : || :: core :: any :: type_name :: < Post > () , table : \"posts\" , invalidates : & [crate :: views :: __AUTUMN_CACHE_READ_ID__recent_posts , crate :: views :: __AUTUMN_CACHE_READ_ID__by_author]"
        ),
        "{out}"
    );
    // ...and the others keep the trait-level one.
    assert!(
        out.contains(
            "method : \"save\" , model : || :: core :: any :: type_name :: < Post > () , table : \"posts\" , invalidates : & [crate :: views :: __AUTUMN_CACHE_READ_ID__recent_posts]"
        ),
        "{out}"
    );
}

#[test]
fn a_method_level_acknowledgement_overrides_the_repository_wide_one() {
    let out = repository_macro(
        quote! { Post, acknowledge_stale = "repository-wide reason" },
        quote! {
            pub trait PostRepository {
                #[acknowledge_stale(reason = "this one method only")]
                async fn delete_by_author_id(&self, author_id: i64) -> ();
            }
        },
    )
    .to_string();
    assert!(
        out.contains(
            "method : \"delete_by_author_id\" , model : || :: core :: any :: type_name :: < Post > () , table : \"posts\" , invalidates : & [] , acknowledged_stale : :: core :: option :: Option :: Some (\"this one method only\")"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "method : \"save\" , model : || :: core :: any :: type_name :: < Post > () , table : \"posts\" , invalidates : & [] , acknowledged_stale : :: core :: option :: Option :: Some (\"repository-wide reason\")"
        ),
        "{out}"
    );
}

#[test]
fn method_level_acknowledge_stale_rejects_an_unknown_key() {
    let bad: ItemTrait = syn::parse_quote! {
        pub trait PostRepository {
            #[acknowledge_stale(why = "nope")]
            async fn delete_by_author_id(&self, author_id: i64) -> ();
        }
    };
    assert!(parse_method_coherence_attrs(&bad).is_err());

    let missing: ItemTrait = syn::parse_quote! {
        pub trait PostRepository {
            #[acknowledge_stale]
            async fn delete_by_author_id(&self, author_id: i64) -> ();
        }
    };
    assert!(parse_method_coherence_attrs(&missing).is_err());
}

#[test]
fn method_level_invalidates_rejects_an_empty_list() {
    let empty: ItemTrait = syn::parse_quote! {
        pub trait PostRepository {
            #[invalidates()]
            async fn delete_by_author_id(&self, author_id: i64) -> ();
        }
    };
    assert!(parse_method_coherence_attrs(&empty).is_err());
}

#[test]
fn repository_without_invalidations_emits_no_invalidator() {
    let out = repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(!out.contains("invalidate_declared_caches"), "{out}");
}

#[test]
fn repository_method_level_edges_apply_only_to_that_method() {
    let out = repository_macro(
        quote! { Post },
        quote! {
            pub trait PostRepository {
                #[invalidates(crate::views::by_author)]
                async fn delete_by_author_id(&self, author_id: i64) -> ();
            }
        },
    )
    .to_string();
    // The descriptor for the annotated method carries the edge...
    assert!(
        out.contains("method : \"delete_by_author_id\" , model : || :: core :: any :: type_name :: < Post > () , table : \"posts\" , invalidates : & [crate :: views :: __AUTUMN_CACHE_READ_ID__by_author]"),
        "{out}"
    );
    // ...and `save` does not.
    assert!(
        out.contains("method : \"save\" , model : || :: core :: any :: type_name :: < Post > () , table : \"posts\" , invalidates : & [] ,"),
        "{out}"
    );
}

#[test]
fn repository_acknowledged_stale_reaches_the_descriptor() {
    let out = repository_macro(
        quote! { Post, acknowledge_stale = "import path only" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(out.contains("import path only"), "{out}");
}

#[test]
fn a_cascade_names_its_child_repository_for_the_closure() {
    // The parent cannot see the grandchild. It names the child so the
    // audit can follow the chain (#2364).
    let out = repository_macro(
        quote! {
            Post,
            dependent(PgCommentRepository, fk = "post_id", on_delete = destroy),
            dependent(PgTagRepository, fk = "post_id", on_delete = restrict)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        out.contains("cascades_into : :: core :: option :: Option :: Some (")
            && out.contains("< PgCommentRepository > :: __AUTUMN_REPOSITORY_NAME"),
        "{out}"
    );
    assert!(
        !out.contains("< PgTagRepository > :: __AUTUMN_REPOSITORY_NAME"),
        "{out}"
    );
    assert!(out.contains("pub const __AUTUMN_REPOSITORY_NAME"), "{out}");
}

#[test]
fn only_a_destroy_cascade_is_followed_down() {
    // `nullify` and `delete_all` are one SQL statement on the child
    // table. They never reach the child's own cascade.
    let out = repository_macro(
        quote! {
            Post,
            dependent(PgCommentRepository, fk = "post_id", on_delete = destroy),
            dependent(PgTagRepository, fk = "post_id", on_delete = nullify),
            dependent(PgVoteRepository, fk = "post_id", on_delete = delete_all)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let link = |child: &str, recurses: &str| {
        out.contains(&format!(
            "< {child} > :: __AUTUMN_REPOSITORY_NAME , {recurses})"
        ))
    };
    assert!(link("PgCommentRepository", "true"), "{out}");
    assert!(link("PgTagRepository", "false"), "{out}");
    assert!(link("PgVoteRepository", "false"), "{out}");
}

#[test]
fn a_dependent_cascade_registers_a_write_against_the_child_model() {
    // `PostRepository::delete_by_id` really does delete `Comment` rows, so
    // a cached read derived from `Comment` is stranded by it. Registering
    // only the parent model here would be a false pass.
    let out = repository_macro(
        quote! {
            Post,
            dependent(PgCommentRepository, fk = "post_id", on_delete = destroy)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        out.contains(
            "method : \"delete_by_id\" , model : < PgCommentRepository > :: __AUTUMN_MODEL_NAME"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "method : \"delete_many\" , model : < PgCommentRepository > :: __AUTUMN_MODEL_NAME"
        ),
        "{out}"
    );
    // A non-cascading write must NOT claim to touch the child.
    assert!(
        !out.contains("method : \"save\" , model : < PgCommentRepository > :: __AUTUMN_MODEL_NAME"),
        "{out}"
    );
}

#[test]
fn a_cascade_names_the_childs_own_model_not_its_repository_name() {
    // The supported escape hatch: `#[repository(Comment)] trait
    // ModerationRepository`. Inferring `Moderation` from the repository's
    // name would intersect nothing, and the audit would report clean while
    // the cascade really does delete `Comment` rows.
    let out = repository_macro(
        quote! {
            Post,
            dependent(PgModerationRepository, fk = "post_id", on_delete = destroy)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        out.contains("model : < PgModerationRepository > :: __AUTUMN_MODEL_NAME"),
        "{out}"
    );
    assert!(!out.contains("\"Moderation\""), "no name guessing: {out}");
}

#[test]
fn a_repository_publishes_its_own_model_for_a_parents_cascade() {
    let out = repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(
        out.contains(
            "pub const __AUTUMN_MODEL_NAME : fn () -> & 'static :: core :: primitive :: str = || :: core :: any :: type_name :: < Post > ()"
        ),
        "{out}"
    );
}

#[test]
fn a_restrict_only_dependent_registers_no_cascade_write() {
    // `on_delete = restrict` probes for child rows and then either rejects
    // the parent delete or proceeds when there are none; it never writes the
    // child's table. Registering it would fail CI over a read that cannot go
    // stale.
    let out = repository_macro(
        quote! {
            Post,
            dependent(PgCommentRepository, fk = "post_id", on_delete = restrict)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        !out.contains("< PgCommentRepository > :: __AUTUMN_MODEL_NAME"),
        "{out}"
    );
}

#[test]
fn a_cascade_write_inherits_the_repositorys_invalidation_edges() {
    let out = repository_macro(
        quote! {
            Post,
            invalidates(crate::views::recent_comments),
            dependent(PgCommentRepository, fk = "post_id", on_delete = nullify)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        out.contains(
            "method : \"delete_by_id\" , model : < PgCommentRepository > :: __AUTUMN_MODEL_NAME , table : \"\" , invalidates : & [crate :: views :: __AUTUMN_CACHE_READ_ID__recent_comments]"
        ),
        "{out}"
    );
}

#[test]
fn a_repository_without_dependents_registers_no_cascade_writes() {
    let out = repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(!out.contains("table : \"\""), "{out}");
}

#[test]
fn parse_repo_args_with_hooks() {
    let tokens: proc_macro2::TokenStream = "Post, hooks = PostHooks".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert_eq!(
        config
            .hooks_type
            .as_ref()
            .map(std::string::ToString::to_string),
        Some("PostHooks".to_string())
    );
    assert!(
        !config.commit_hooks,
        "ordinary hooks must not opt into the durable commit-hook queue"
    );
}

#[test]
fn parse_repo_args_with_commit_hooks() {
    let tokens: proc_macro2::TokenStream = "Post, hooks = PostHooks, commit_hooks = true"
        .parse()
        .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert!(config.hooks_type.is_some());
    assert!(config.commit_hooks);
}

#[test]
fn parse_repo_args_rejects_commit_hooks_without_hooks() {
    let tokens: proc_macro2::TokenStream = "Post, commit_hooks = true".parse().unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("commit hooks require a hook type");
    };
    assert!(
        err.to_string().contains("requires hooks"),
        "unexpected error: {err}"
    );
}

#[test]
fn repository_macro_generates_grouped_sum_method() {
    // §1364: a `sum_<col>_grouped_by_<group>` declaration becomes an
    // inherent method returning a lazy `GroupedAggregate` builder, backed
    // by a parameterized `sql_query` with a `QueryableByName` row. Postgres
    // widens `SUM`, so the aggregate is `CAST` to the declared value type
    // (`Option<i64>` → `bigint`) to keep the round-trip exact.
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn sum_score_grouped_by_post_id() -> Vec<(i64, Option<i64>)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("pub fn sum_score_grouped_by_post_id"),
        "grouped-aggregate method must be generated: {generated}"
    );
    assert!(
        generated.contains(":: autumn_web :: aggregate :: GroupedAggregate"),
        "method must return the runtime GroupedAggregate builder: {generated}"
    );
    assert!(
        generated.contains("QueryableByName"),
        "aggregate must load through a typed QueryableByName row: {generated}"
    );
    assert!(
        generated.contains("AS bigint"),
        "SUM must be CAST to the declared value type (bigint): {generated}"
    );
    // Filter values are bound as Nullable parameters, never interpolated.
    assert!(
        generated.contains("Nullable"),
        "filter/tenant values must be bound as Nullable parameters: {generated}"
    );
}

#[test]
fn repository_macro_grouped_avg_casts_to_double_precision() {
    // AVG rolls up to `Option<f64>` via an explicit double-precision cast.
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn avg_score_grouped_by_post_id() -> Vec<(i64, Option<f64>)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("pub fn avg_score_grouped_by_post_id"),
        "avg grouped-aggregate method must be generated: {generated}"
    );
    assert!(
        generated.contains("AS double precision"),
        "AVG must be cast to double precision: {generated}"
    );
}

#[test]
fn repository_macro_grouped_count_tenant_scoped_predicate() {
    // A tenant-scoped grouped COUNT composes the same `tenant_id` predicate
    // as `count`, resolving the active tenant before the query.
    let generated = repository_macro(
        quote! { Event, table = "events", tenant_scoped },
        quote! {
            pub trait EventRepository {
                fn count_grouped_by_kind() -> Vec<(String, i64)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("pub fn count_grouped_by_kind"),
        "count grouped-aggregate method must be generated: {generated}"
    );
    assert!(
        generated.contains("COUNT(*)"),
        "count aggregate must use COUNT(*): {generated}"
    );
    assert!(
        generated.contains("tenant_id ="),
        "tenant-scoped aggregate must filter by tenant_id: {generated}"
    );
    assert!(
        generated.contains("current_tenant_string"),
        "tenant-scoped aggregate must resolve the active tenant: {generated}"
    );
}

#[test]
fn repository_macro_grouped_aggregate_rejects_across_tenants_without_shard_set() {
    // §1364 tenant-isolation: a sharded + tenant-scoped grouped aggregate
    // must reject `across_tenants()` cross-shard queries (sum/avg/min/max
    // cannot be merged across shards). The guard must fire purely on the
    // runtime `across_tenants` flag, NOT on a live shard set being present —
    // otherwise a repo built without shard context (e.g. `with_pool_untracked`,
    // where `__autumn_shards` is `None`) would slip past and silently return a
    // PARTIAL result over only the current pool.
    let generated = repository_macro(
        quote! { Event, table = "events", tenant_scoped, sharded },
        quote! {
            pub trait EventRepository {
                fn sum_score_grouped_by_kind() -> Vec<(String, Option<i64>)>;
            }
        },
    )
    .to_string();

    // Isolate the generated aggregate method body so the assertions below
    // target the aggregate guard specifically (not some other cross-shard
    // surface on the same repo).
    let pos = generated
        .find("pub fn sum_score_grouped_by_kind")
        .expect("sharded+tenant_scoped grouped aggregate method must be generated");
    let section = &generated[pos..];

    // The rejection guard must be present in the aggregate body.
    assert!(
        section.contains("cross-shard grouped aggregates are not supported"),
        "sharded+tenant_scoped grouped aggregate must reject across_tenants: {section}"
    );
    // The guard must key off the runtime `across_tenants` flag.
    assert!(
        section.contains("across_tenants"),
        "aggregate guard must reference the across_tenants flag: {section}"
    );
    // The guard condition must NOT depend on a shard set being loaded —
    // `__autumn_shards.is_some()` gating is exactly the no-shard-set hole
    // this fix closes. Check the tokens up to the rejection so we assert on
    // the guard condition, not on unrelated fan-out code elsewhere.
    let guard_end = section
        .find("cross-shard grouped aggregates are not supported")
        .expect("rejection message must be present");
    let guard_cond = &section[..guard_end];
    assert!(
        !guard_cond.contains("__autumn_shards . is_some")
            && !guard_cond.contains("__autumn_shards.is_some"),
        "aggregate guard condition must not depend on __autumn_shards being Some: {guard_cond}"
    );
}

#[test]
fn repository_macro_m2m_tenant_scope_rejects_across_tenants_on_sharded_repo() {
    // PR #2177: `#[votable]`'s `react()`/`reaction_of()` resolve their tenant
    // scope through `M2mConnSource::__autumn_m2m_tenant_scope()` before acquiring
    // any connection. On a sharded repository there is no single right shard for
    // an `across_tenants()` reaction: a write would mutate whichever shard backs
    // the routed pool, and a read would silently return `None` for edges on other
    // shards. The scope method must therefore reject, keyed off the runtime
    // `across_tenants` flag alone — no `__autumn_shards` conjunct, or
    // `with_pool_untracked` repos slip past.
    let generated = repository_macro(
        quote! { Event, table = "events", tenant_scoped, sharded },
        quote! {
            pub trait EventRepository {}
        },
    )
    .to_string();

    let pos = generated
        .find("fn __autumn_m2m_tenant_scope")
        .expect("sharded+tenant_scoped repo must implement __autumn_m2m_tenant_scope");
    let section = &generated[pos..];
    let guard_end = section
        .find("cross-shard reactions are not supported")
        .expect("sharded+tenant_scoped tenant scope must carry the cross-shard reject");
    let guard_cond = &section[..guard_end];
    assert!(
        guard_cond.contains("across_tenants"),
        "reaction guard must key off the across_tenants flag: {guard_cond}"
    );
    assert!(
        !guard_cond.contains("__autumn_shards . is_some")
            && !guard_cond.contains("__autumn_shards.is_some"),
        "reaction guard condition must not depend on __autumn_shards being \
         Some: {guard_cond}"
    );

    // A non-sharded tenant_scoped repo must NOT carry the reject — its
    // across_tenants() mode legitimately reads/writes the single pool.
    let unsharded = repository_macro(
        quote! { Event, table = "events", tenant_scoped },
        quote! {
            pub trait EventRepository {}
        },
    )
    .to_string();
    assert!(
        !unsharded.contains("cross-shard reactions are not supported"),
        "non-sharded tenant_scoped repo must not reject across_tenants \
         reactions"
    );
}

#[test]
fn repository_macro_find_in_batches_rejects_across_tenants_without_shard_set() {
    // §1692: a sharded + tenant-scoped `find_in_batches`/`find_each` must
    // reject `across_tenants()` batched iteration purely on the runtime
    // `across_tenants` flag — NOT on a live shard set being present. Gating on
    // `__autumn_shards.is_some()` missed the no-shard-set case (e.g. a repo
    // built via `with_pool_untracked`, where `__autumn_shards` is `None`),
    // which slipped past the guard and silently streamed a PARTIAL result over
    // only the current pool instead of rejecting.
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // Isolate the generated `fetch_batch_after` body so the assertions below
    // target the batch guard specifically.
    let pos = generated
        .find("async fn fetch_batch_after")
        .expect("sharded+tenant_scoped batched iteration must be generated");
    let section = &generated[pos..];

    // The rejection guard must be present in the batch body.
    assert!(
        section.contains("cross-shard batched iteration is not supported"),
        "sharded+tenant_scoped find_in_batches must reject across_tenants: {section}"
    );
    // The guard must key off the runtime `across_tenants` flag.
    assert!(
        section.contains("across_tenants"),
        "batch guard must reference the across_tenants flag: {section}"
    );
    // The guard condition must NOT depend on a shard set being loaded —
    // `__autumn_shards.is_some()` gating is exactly the no-shard-set hole this
    // fix closes. Check the tokens up to the rejection so we assert on the
    // guard condition, not on unrelated fan-out code elsewhere.
    let guard_end = section
        .find("cross-shard batched iteration is not supported")
        .expect("rejection message must be present");
    let guard_cond = &section[..guard_end];
    assert!(
        !guard_cond.contains("__autumn_shards . is_some")
            && !guard_cond.contains("__autumn_shards.is_some"),
        "batch guard condition must not depend on __autumn_shards being Some: {guard_cond}"
    );
}

#[test]
fn repository_macro_count_rejects_across_tenants_without_shard_set() {
    // §1692: a sharded + tenant-scoped `count` fans out across shards when a
    // shard set is loaded (count is legitimately mergeable). But when
    // `across_tenants()` is set and NO shard set is configured (e.g. a repo
    // built via `with_pool_untracked`, where `__autumn_shards` is `None`), the
    // old `if let Some(..)` gate fell through to a single-pool count and
    // silently returned a PARTIAL result. It must instead reject.
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // Isolate the generated `count` dispatch body.
    let pos = generated
        .find("async fn count")
        .expect("sharded+tenant_scoped count must be generated");
    let section = &generated[pos..pos + 900];

    // The fan-out path (shard set present) must be preserved.
    assert!(
        section.contains("fan_out_shards"),
        "sharded+tenant_scoped count must still fan out across shards: {section}"
    );
    // The no-shard-set case must reject rather than fall through to a
    // single-pool count.
    assert!(
        section.contains("cross-shard count requires a configured shard set"),
        "sharded+tenant_scoped count must reject across_tenants without a shard set: {section}"
    );
}

#[test]
fn repository_macro_grouped_aggregate_excludes_null_group_keys() {
    // §1364: because the declared key type is non-nullable (and `Option<K>`
    // is a compile error), a NULL group would fail to deserialize at
    // runtime. The generated SQL must always guard the raw group column
    // with `IS NOT NULL` so NULL-key rows are silently excluded — safe even
    // when the column is already NOT NULL (the planner drops the predicate).
    let generated = repository_macro(
        quote! { Vote, table = "votes" },
        quote! {
            pub trait VoteRepository {
                fn sum_value_grouped_by_post_id() -> Vec<(i64, Option<i64>)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("pub fn sum_value_grouped_by_post_id"),
        "grouped-aggregate method must be generated: {generated}"
    );
    assert_eq!(
        generated.matches("IS NOT NULL").count(),
        1,
        "grouped aggregate must emit exactly one `IS NOT NULL` group-key guard: {generated}"
    );
}

#[test]
fn repository_macro_grouped_bucket_timestamptz_key_truncates_in_utc() {
    // §1364 timezone correctness: a `Timestamp` (Postgres `timestamptz`)
    // bucket key must truncate in an explicit UTC zone via the 3-arg
    // `date_trunc('unit', col, 'UTC')` form (Postgres 12+). The 2-arg form
    // would truncate in the DB session `TimeZone`, drifting bucket
    // boundaries across deployments even though the API exposes UTC.
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn count_grouped_by_created_at() -> Vec<(::autumn_web::time::Timestamp, i64)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("pub fn count_grouped_by_created_at"),
        "grouped-aggregate method must be generated: {generated}"
    );
    // The emitted bucket expression pins truncation to UTC.
    assert!(
        generated.contains("date_trunc('{unit}', {col}{zone})"),
        "bucket expression must be built from the parameterized template: {generated}"
    );
    assert!(
        generated.contains("\", 'UTC'\""),
        "timestamptz bucket key must supply the UTC zone argument so \
         date_trunc truncates in UTC (#1364): {generated}"
    );
    // The key loads and binds through its Diesel wrapper.
    assert!(
        generated.contains("deserialize_as = :: autumn_web :: db :: SqlTimestamp")
            && generated.contains("__eq . map (:: autumn_web :: db :: SqlTimestamp :: from)"),
        "a Timestamp key must load and bind through SqlTimestamp: {generated}"
    );
    assert!(
        generated.contains("sql_types :: Timestamptz"),
        "a Timestamp key is a timestamptz column: {generated}"
    );
}

#[test]
fn repository_macro_grouped_bucket_timestamp_key_has_no_zone() {
    // A civil `DateTime` (Postgres `timestamp WITHOUT time zone`) bucket key
    // is a deterministic field truncation, so it keeps the plain 2-arg
    // `date_trunc('unit', col)` with an EMPTY zone argument — no `'UTC'`.
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn count_grouped_by_created_at() -> Vec<(::autumn_web::time::civil::DateTime, i64)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("pub fn count_grouped_by_created_at"),
        "grouped-aggregate method must be generated: {generated}"
    );
    // Still built from the same parameterized bucket template …
    assert!(
        generated.contains("date_trunc('{unit}', {col}{zone})"),
        "bucket expression must be built from the parameterized template: {generated}"
    );
    // … but with an empty zone argument, so no `'UTC'` is ever added.
    assert!(
        !generated.contains("'UTC'"),
        "timestamp bucket key must NOT pin truncation to UTC — it is a \
         deterministic field truncation (#1364): {generated}"
    );
    assert!(
        generated.contains("deserialize_as = :: autumn_web :: db :: SqlDateTime"),
        "a civil DateTime key must load through SqlDateTime: {generated}"
    );
}

#[test]
fn repository_macro_grouped_aggregate_requires_return_type() {
    // Omitting the `-> Vec<(K, V)>` return type is a compile error with a
    // helpful message (the macro can't infer the key/value SQL types).
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn count_grouped_by_post_id();
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error"),
        "missing return type must emit a compile_error: {generated}"
    );
    assert!(
        generated.contains("must declare its result type"),
        "compile_error must explain the missing `-> Vec<(K, V)>`: {generated}"
    );
}

#[test]
fn repository_macro_grouped_avg_wrong_value_type_is_error() {
    // §1364 review: `avg` always casts to double precision, so declaring a
    // non-`Option<f64>` value type must be a compile error (QueryableByName
    // would otherwise silently reinterpret the float bytes).
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn avg_score_grouped_by_post_id() -> Vec<(i64, Option<i64>)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error"),
        "avg with a non-Option<f64> value must emit a compile_error: {generated}"
    );
    assert!(
        generated.contains("avg must declare its value type as"),
        "compile_error must name the avg value-type rule: {generated}"
    );
}

#[test]
fn repository_macro_grouped_count_wrong_value_type_is_error() {
    // §1364 review: `count` always produces bigint (i64); a mis-declared
    // width is a compile error rather than a runtime width mismatch.
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn count_grouped_by_kind() -> Vec<(String, i32)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error"),
        "count with a non-i64 value must emit a compile_error: {generated}"
    );
    assert!(
        generated.contains("count must declare its value type as"),
        "compile_error must name the count value-type rule: {generated}"
    );
}

#[test]
fn repository_macro_grouped_sum_wrong_value_type_is_error() {
    // §1364 review: `sum`/`min`/`max` return SQL NULL over an empty or
    // all-NULL group, so a non-`Option<T>` value type must be a compile
    // error (QueryableByName cannot deserialize NULL into a non-nullable
    // value — it would fail at runtime).
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn sum_value_grouped_by_post_id() -> Vec<(i64, i64)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error"),
        "sum with a non-Option value must emit a compile_error: {generated}"
    );
    assert!(
        generated.contains("must declare its value type as"),
        "compile_error must name the sum value-type rule: {generated}"
    );
}

#[test]
fn repository_macro_grouped_nullable_key_is_error() {
    // §1364 review: a nullable group key (`K = Option<T>`) is unsupported —
    // it would nest into `Nullable<Nullable<T>>` on filter binds.
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn count_grouped_by_post_id() -> Vec<(Option<i64>, i64)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error"),
        "nullable group key must emit a compile_error: {generated}"
    );
    assert!(
        generated.contains("nullable group keys are unsupported"),
        "compile_error must explain nullable group keys are unsupported: {generated}"
    );
}

#[test]
fn repository_macro_grouped_aggregate_guards_encrypted_columns() {
    // §1364 encryption correctness: whether a column is `#[encrypted(...)]` is
    // declared on the model and known only at runtime — the repository macro sees
    // the trait, not the model's fields — so a `compile_error!` cannot name the
    // encrypted column. The generated grouped-aggregate method instead emits a
    // runtime guard against the same `is_encrypted_column` registry the `find_by`
    // surface consults, rejecting both the group column and the aggregated
    // numeric column before running any SQL. It fires only for genuinely
    // encrypted columns, so non-encrypted grouping is unchanged, as the other
    // grouped-aggregate tests assert.
    let generated = repository_macro(
        quote! { Event, table = "events" },
        quote! {
            pub trait EventRepository {
                fn sum_secret_grouped_by_email() -> Vec<(String, Option<i64>)>;
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("is_encrypted_column"),
        "grouped aggregate must guard against encrypted columns at runtime: {generated}"
    );
    // Both the group column and the aggregated value column are guarded.
    assert!(
        generated.contains("\"email\""),
        "guard must check the group column `email`: {generated}"
    );
    assert!(
        generated.contains("\"secret\""),
        "guard must check the aggregated value column `secret`: {generated}"
    );
    assert!(
        generated.contains("not supported on the encrypted"),
        "guard message must name the encrypted-column restriction: {generated}"
    );
    assert!(
        generated.contains("Use a raw query"),
        "guard message must point to the raw-SQL escape hatch: {generated}"
    );
}

#[test]
fn parse_grouped_aggregate_name_shapes() {
    assert_eq!(
        parse_grouped_aggregate_name("count_grouped_by_post_id"),
        Some((AggKind::Count, None, "post_id".to_string()))
    );
    assert_eq!(
        parse_grouped_aggregate_name("sum_amount_grouped_by_user_id"),
        Some((
            AggKind::Sum,
            Some("amount".to_string()),
            "user_id".to_string()
        ))
    );
    assert_eq!(
        parse_grouped_aggregate_name("avg_score_grouped_by_day"),
        Some((AggKind::Avg, Some("score".to_string()), "day".to_string()))
    );
    // Not a grouped-aggregate name → None (falls through to derived queries).
    assert_eq!(parse_grouped_aggregate_name("find_by_post_id"), None);
}

#[test]
fn repository_macro_implements_m2m_conn_source() {
    // The many-to-many mutation traits generated by `#[model]`
    // (`#[has_many(Tag, through = post_tags)]`) are blanket-implemented
    // for `M2mConnSource<Model = Post>`; `#[repository(Post, ...)]` must
    // emit exactly that impl on the generated `PgPostRepository`, wired
    // to the same primary-pool connection helper mutating methods use.
    let generated = repository_macro(
        quote! { Post, table = "posts" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated
            .contains("impl :: autumn_web :: repository :: M2mConnSource for PgPostRepository"),
        "expected an M2mConnSource impl for the generated repository struct: {generated}"
    );
    assert!(
        generated.contains("type Model = Post ;"),
        "expected the M2mConnSource::Model associated type to be the repository's model: {generated}"
    );
    assert!(
        generated.contains("__autumn_m2m_write_conn"),
        "expected the M2mConnSource method to be generated"
    );
}

/// #2284: each repository tells the `#[commentable]` helpers its own
/// soft-delete fact.
#[test]
fn repository_macro_reports_its_own_soft_delete_fact() {
    let fact = |args| {
        let generated = repository_macro(args, quote! { pub trait PostRepository {} }).to_string();
        let start = generated
            .find("fn __autumn_m2m_soft_delete")
            .unwrap_or_else(|| panic!("expected the soft-delete fact: {generated}"));
        let body = &generated[start..];
        let end = body.find('}').expect("method body");
        body[..end].to_owned()
    };

    let soft = fact(quote! { Post, table = "posts", soft_delete });
    assert!(soft.contains("Some (true)"), "{soft}");

    let plain = fact(quote! { Post, table = "posts" });
    assert!(plain.contains("Some (false)"), "{plain}");
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_mutation_prechecks_pin_reads_to_primary() {
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", policy = PostPolicy },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // The PUT/DELETE handlers load the row before writing (404 + policy
    // decision). Under replication lag a replica read could 404 or
    // authorize against a stale row even though the write itself runs on
    // the primary — mutation prechecks must be read-your-writes safe.
    assert_eq!(
        generated
            .matches("repo . on_primary () . find_by_id")
            .count(),
        2,
        "update/delete prechecks must pin find_by_id to the primary"
    );

    // The plain GET endpoint is an ordinary read and stays on the
    // replica route.
    let get_fn = generated
        .find("async fn post_api_get")
        .expect("get handler must be generated");
    let get_end = generated[get_fn..]
        .find("async fn post_api_create")
        .map_or(generated.len(), |offset| get_fn + offset);
    let section = &generated[get_fn..get_end];
    assert!(
        section.contains("repo . find_by_id"),
        "get handler must read through the repository: {section}"
    );
    assert!(
        !section.contains("on_primary"),
        "get handler reads must stay replica-eligible: {section}"
    );
}

#[cfg(feature = "api")]
/// Extract the generated `<prefix>_api_list` handler function body from the
/// full macro output — bounded by the following generated item so
/// assertions don't accidentally match the always-present `find_all` trait
/// method or the sibling CRUD handlers.
fn list_handler_section(generated: &str) -> &str {
    let start = generated
        .find("async fn post_api_list")
        .expect("list handler must be generated");
    let rest = &generated[start..];
    let end = rest
        .find("fn __autumn_openapi_schemas_post_api_list")
        .expect("list schema registration must follow the list handler");
    &rest[..end]
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_list_paginates_by_default() {
    // #1237: the default JSON list endpoint paginates via `page()` instead
    // of streaming the whole table with `find_all()`.
    let generated = repository_macro(
        quote! { Post, api = "/api/posts" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let section = list_handler_section(&generated);
    assert!(
        section.contains("__autumn_page_req : :: autumn_web :: pagination :: PageRequest"),
        "list handler must accept a PageRequest: {section}"
    );
    assert!(
        section.contains("repo . page (& __autumn_page_req)"),
        "list handler must call repo.page(): {section}"
    );
    assert!(
        section.contains(":: autumn_web :: pagination :: Page < Post >"),
        "list handler must return a Page envelope: {section}"
    );
    assert!(
        !section.contains("find_all"),
        "default list handler must not call find_all(): {section}"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_scope_list_applies_the_repository_rules() {
    // The scope writes its own query, so the handler applies the tenant and
    // soft-delete rules to its rows, before it counts them for the page.
    let generate = |attr: proc_macro2::TokenStream| {
        repository_macro(attr, quote! { pub trait PostRepository {} }).to_string()
    };
    let retain = "Post :: __autumn_preload_retain (records) ?";
    for flag in ["tenant_scoped", "soft_delete"] {
        let flag = quote::format_ident!("{flag}");
        let generated = generate(quote! {
            Post, api = "/api/posts", policy = PostPolicy, scope = PostScope, #flag
        });
        let section = list_handler_section(&generated);
        let kept = section
            .find(retain)
            .unwrap_or_else(|| panic!("{flag}: scope rows must be filtered: {section}"));
        let paged = section.find("paginate_in_memory").expect("a page");
        assert!(kept < paged, "{flag}: filter before the page: {section}");
    }
    let generated = generate(quote! {
        Post, api = "/api/posts", policy = PostPolicy, scope = PostScope
    });
    assert!(!list_handler_section(&generated).contains(retain));
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_list_cursor_mode_uses_cursor_page() {
    // #1237: declaring `cursor_key` opts the list endpoint into keyset mode,
    // reusing the generated `cursor_page()` + `CursorPage`.
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", cursor_key = created_at },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let section = list_handler_section(&generated);
    assert!(
        section.contains("__autumn_cursor_req : :: autumn_web :: pagination :: CursorRequest"),
        "cursor list handler must accept a CursorRequest: {section}"
    );
    assert!(
        section.contains("repo . cursor_page (& __autumn_cursor_req)"),
        "cursor list handler must call repo.cursor_page(): {section}"
    );
    assert!(
        section.contains(":: autumn_web :: pagination :: CursorPage < Post >"),
        "cursor list handler must return a CursorPage envelope: {section}"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_list_documents_pagination_in_openapi() {
    // #1237: OpenAPI describes the page/size query params and the Page
    // response envelope for the list operation.
    let generated = repository_macro(
        quote! { Post, api = "/api/posts" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("fn __autumn_openapi_schemas_post_api_list"),
        "a register_schemas hook must be emitted for the list route"
    );
    assert!(
        generated.contains("\"PostPage\""),
        "list response must reference the PostPage envelope schema"
    );
    assert!(
        generated.contains("\"total_pages\""),
        "the Page envelope schema must document total_pages"
    );
    assert!(
        generated.contains("\"page\"") && generated.contains("\"size\""),
        "the query schema must document page and size params"
    );
}

/// Slice `generated` from `start` up to `end` (or the end of the string).
fn section_between<'a>(generated: &'a str, start: &str, end: &str) -> &'a str {
    let from = generated
        .find(start)
        .unwrap_or_else(|| panic!("missing `{start}` in generated code"));
    let rest = &generated[from..];
    let to = rest.find(end).unwrap_or(rest.len());
    &rest[..to]
}

#[test]
fn repository_macro_save_validates_after_normalize_before_insert() {
    // #2586: `save` runs the model's `#[validate]` rules on every caller —
    // a job, a seed, a resolver — not only the generated REST handlers.
    // Order: normalize, then validate, then insert.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = section_between(&generated, "async fn save (", "async fn update (");

    let normalize_at = section
        .find("spez_normalize_insert ()")
        .expect("save must normalize the payload");
    // Pinned to the exact emitted form: `new` is already a `&New*`, so an
    // extra borrow would validate only via `validator`'s blanket
    // `impl Validate for &T`. Assert the shape that does not rely on it.
    let validate_at = section
        .find("MaybeValidate (new)")
        .expect("save must validate the payload");
    let insert_at = section.find("insert_into").expect("save must insert");
    assert!(
        normalize_at < validate_at && validate_at < insert_at,
        "save must normalize, then validate, then insert: {section}"
    );
}

#[test]
fn repository_macro_save_validates_on_every_config_branch() {
    // #2586 names four `save` bodies — blind, hooked, tenant-scoped and
    // versioned. The splice sits at the one point they are composed, so
    // prove that rather than trusting it.
    for attr in [
        quote! { Post },
        quote! { Post, hooks = PostHooks },
        quote! { Post, tenant_scoped },
        quote! { Post, versioned = true },
        quote! { Post, tenant_scoped, sharded },
    ] {
        let label = attr.to_string();
        let generated = repository_macro(attr, quote! { pub trait PostRepository {} }).to_string();
        let section = section_between(&generated, "async fn save (", "async fn update (");
        assert!(
            section.contains("MaybeValidate (new)"),
            "`{label}` must validate on the insert path: {section}"
        );
    }
}

#[test]
fn repository_macro_hooked_save_validates_before_before_create() {
    // #2586: on a hooked repository the rules run before `before_create`,
    // as `docs/guide/forms.md` states.
    let generated = repository_macro(
        quote! { Post, hooks = PostHooks },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = section_between(&generated, "async fn save (", "async fn update (");

    let validate_at = section
        .find("MaybeValidate (new)")
        .expect("hooked save must validate the payload");
    let hook_at = section
        .find("before_create")
        .expect("hooked save must run before_create");
    assert!(
        validate_at < hook_at,
        "validation must run before the before_create hook: {section}"
    );
}

#[test]
fn repository_macro_save_many_validates_each_row_before_insert() {
    // #2586: the bulk insert path validates every row before writing any.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = section_between(
        &generated,
        "async fn save_many (",
        "async fn save_many_skip_invalid (",
    );

    let validate_at = section
        .find("MaybeValidate (__autumn_row)")
        .expect("save_many must validate each row");
    let insert_at = section.find("insert_into").expect("save_many must insert");
    assert!(
        validate_at < insert_at,
        "every row must be validated before the batch insert: {section}"
    );
}

#[test]
fn repository_macro_save_many_skip_invalid_normalizes_and_reports_rows() {
    // #2586: skip-invalid keeps its partial-success contract — a row the
    // model rejects is reported by index, not raised. It also normalizes
    // first, so validators see the same canonical value `save` gives them.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = section_between(
        &generated,
        "async fn save_many_skip_invalid (",
        "async fn update_many (",
    );

    let normalize_at = section
        .find("spez_normalize_insert_many ()")
        .expect("skip-invalid must normalize rows");
    let validate_at = section
        .find("MaybeValidate (__autumn_row)")
        .expect("skip-invalid must validate rows");
    assert!(
        normalize_at < validate_at,
        "rows must be normalized before validation: {section}"
    );
    // Reported, not raised: the rejected index is pushed onto `failures`
    // rather than `?`-propagated. `failures . push` alone would pass on the
    // unchanged code (hook and constraint failures already use it), so pin
    // the arm the validation pass writes.
    assert!(
        section.contains("::core::result::Result::Err (err) => failures . push ((idx , err))")
            || section.contains(
                ":: core :: result :: Result :: Err (err) => failures . push ((idx , err))"
            ),
        "an invalid row must be reported by index, not raised: {section}"
    );
}

#[test]
fn repository_macro_hooked_save_many_skip_invalid_validates_before_hook() {
    // #2586: same contract on the hooked skip-invalid path.
    let generated = repository_macro(
        quote! { Post, hooks = PostHooks },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = section_between(
        &generated,
        "async fn save_many_skip_invalid (",
        "async fn update_many (",
    );

    let validate_at = section
        .find("MaybeValidate (& item)")
        .expect("hooked skip-invalid must validate rows");
    let hook_at = section
        .find("before_create")
        .expect("hooked skip-invalid must run before_create");
    assert!(
        validate_at < hook_at,
        "validation must run before before_create: {section}"
    );
}

#[test]
fn repository_macro_find_or_create_by_validates_before_insert() {
    // #2586: the get-or-insert path validates only when it is about to
    // insert, so an existing row is still returned for a payload the model
    // would reject.
    let generated = repository_macro(
        quote! { Post },
        quote! {
            pub trait PostRepository {
                fn find_or_create_by_slug(&self, slug: String, new: &NewPost);
            }
        },
    )
    .to_string();
    // Bound on the next generated item. `HasTenantIdColumn` is emitted only
    // for a tenant_scoped repository, so it would never match here and the
    // "section" would run to the end of the output.
    let section = section_between(
        &generated,
        "pub async fn find_or_create_by_slug",
        "pub async fn preload",
    );

    let lookup_at = section
        .find("__autumn_acquire_read_conn")
        .expect("get-or-insert must look up first");
    let validate_at = section
        .find("MaybeValidate (new)")
        .expect("get-or-insert must validate the payload");
    let insert_at = section
        .find("insert_into")
        .expect("get-or-insert must insert");
    assert!(
        lookup_at < validate_at && validate_at < insert_at,
        "validation must sit between the lookup and the insert: {section}"
    );
}

#[test]
fn repository_macro_upsert_many_stays_unvalidated() {
    // #2586 guard rail: `upsert_many` takes whole models and Postgres
    // decides per row whether the statement inserts or updates, so there is
    // no insert to hang the rule on. `docs/guide/forms.md` documents the
    // carve-out; pin it so it cannot drift silently.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    // Bounded on the inherent impl that follows the trait impl. Note
    // `impl PostRepository for PgPostRepository` does not match this needle.
    let section = section_between(
        &generated,
        "async fn upsert_many (",
        "impl PgPostRepository",
    );
    assert!(
        !section.contains("MaybeValidate"),
        "upsert_many is a documented carve-out: {section}"
    );
}

#[test]
fn repository_macro_blind_update_still_validates_nothing() {
    // #2586 guard rail: the fix is insert-only. A no-hooks, no-knob
    // repository keeps the documented blind update path.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = section_between(&generated, "async fn update (", "async fn delete_by_id (");

    assert!(
        !section.contains("MaybeValidate"),
        "the blind update path must stay unvalidated: {section}"
    );
}

/// A GET is never stored or replayed, so only the three mutating routes stop
/// at a replay.
#[cfg(feature = "api")]
#[test]
fn repository_macro_api_adds_the_replay_layer_only_to_mutating_routes() {
    let generated = repository_macro(
        quote! { Post, api = "/api/posts" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let layered = |handler: &str| {
        let start = generated
            .find(&format!("one_handler ({handler})"))
            .unwrap_or_else(|| panic!("no route for {handler}"));
        let rest = &generated[start..];
        let end = rest.find("name :").unwrap_or(rest.len());
        rest[..end].contains("IdempotencyReplayLayer")
    };
    for (handler, expected) in [
        ("post_api_list", false),
        ("post_api_get", false),
        ("post_api_create", true),
        ("post_api_update", true),
        ("post_api_delete", true),
    ] {
        assert_eq!(layered(handler), expected, "{handler}");
    }
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_create_validates_before_save() {
    // #1253: create runs `#[validate]` rules (via autoref `MaybeValidate`)
    // before the insert, returning 422 on failure.
    let generated = repository_macro(
        quote! { Post, api = "/api/posts" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let start = generated
        .find("async fn post_api_create")
        .expect("create handler must be generated");
    let rest = &generated[start..];
    let end = rest
        .find("fn __autumn_route_info_post_api_create")
        .unwrap_or(rest.len());
    let section = &rest[..end];

    let validate_at = section
        .find("MaybeValidate")
        .expect("create handler must validate the payload");
    let save_at = section
        .find("repo . save")
        .expect("create handler must save");
    assert!(
        validate_at < save_at,
        "validation must run before the insert: {section}"
    );
    assert!(
        section.contains("autumn_maybe_validate"),
        "create handler must call autumn_maybe_validate: {section}"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_update_validates() {
    // #1253: the update path applies the same validate-then-422 wiring.
    let generated = repository_macro(
        quote! { Post, api = "/api/posts" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let start = generated
        .find("async fn post_api_update")
        .expect("update handler must be generated");
    let rest = &generated[start..];
    let end = rest
        .find("fn __autumn_route_info_post_api_update")
        .unwrap_or(rest.len());
    let section = &rest[..end];
    assert!(
        section.contains("MaybeValidate (& patch)"),
        "update handler must validate the patch payload: {section}"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_policy_update_validates_after_policy_check() {
    // #1719 follow-up: on the policy-backed update handler, payload
    // validation (422) must run *after* the existence load (404) and the
    // policy's authorization gate (403), so a policy-gated
    // PUT/PATCH with an invalid body still returns 404/403 before 422.
    // Validation-first here regressed the ordering (Codex P2).
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", policy = PostPolicy },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let start = generated
        .find("async fn post_api_update")
        .expect("policy update handler must be generated");
    let rest = &generated[start..];
    let end = rest
        .find("fn __autumn_route_info_post_api_update")
        .unwrap_or(rest.len());
    let section = &rest[..end];

    let policy_at = section
        .find("__check_policy_update_payload_scoped")
        .expect("policy update handler must run the scoped policy check");
    let validate_at = section
        .find("autumn_maybe_validate")
        .expect("policy update handler must validate the patch payload");
    assert!(
        policy_at < validate_at,
        "policy check (403) and existence load (404) must run before \
         patch validation (422): {section}"
    );
}

#[test]
fn repository_macro_no_hooks_validate_on_update_emits_from_patch() {
    // #1801: with `validate_on_update = fetch` on a plain no-hooks repo, the
    // generated single-record `update` body validates the effective merged
    // model via `from_patch` (existing row ∪ patch), surfacing the standard
    // 422 for a patch that only becomes invalid once merged.
    let generated = repository_macro(
        quote! { Post, validate_on_update = fetch },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = update_section(&generated);
    assert!(
        section.contains("from_patch"),
        "validate_on_update = fetch must emit a from_patch merged-model check \
         on the no-hooks update path: {section}"
    );
}

#[test]
fn repository_macro_tenant_scoped_validate_on_update_tenant_filters_load() {
    // #1801 follow-up: on a `tenant_scoped` no-hooks repo WITH the knob, the
    // blind (no version-check) sub-branch must load the current row for
    // merged validation through the SAME tenant filter its own blind UPDATE
    // uses — otherwise a cross-tenant `id` would load a foreign row and
    // surface 422 instead of the correct 404. Assert the update body both
    // emits the `from_patch` merged check and tenant-filters the load.
    let generated = repository_macro(
        quote! { Post, tenant_scoped, validate_on_update = fetch },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = update_section(&generated);
    assert!(
        section.contains("from_patch"),
        "tenant_scoped + validate_on_update = fetch must emit a from_patch \
         merged-model check: {section}"
    );
    assert!(
        section.contains("tenant_id . eq"),
        "the tenant_scoped blind merged-validation load must be tenant-filtered \
         (tenant_id.eq), matching its own blind UPDATE: {section}"
    );
}

#[test]
fn repository_macro_versioned_validate_on_update_emits_from_patch() {
    // #1801 follow-up: a `versioned` no-hooks repo WITH the knob emits the
    // merged-model `from_patch` check on its update body too.
    let generated = repository_macro(
        quote! { Post, versioned = true, validate_on_update = fetch },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = update_section(&generated);
    assert!(
        section.contains("from_patch"),
        "versioned + validate_on_update = fetch must emit a from_patch \
         merged-model check: {section}"
    );
}

#[test]
fn repository_macro_no_hooks_without_knob_has_no_from_patch() {
    // #1801 AC #2: without the opt-in knob, the blind no-hooks update path
    // stays byte-for-byte as before — no `from_patch` call, so no
    // unconditional extra SELECT or merged validation.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = update_section(&generated);
    assert!(
        !section.contains("from_patch"),
        "a no-hooks repo without validate_on_update must not emit a from_patch \
         merged-model check on the update path: {section}"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_policy_update_validates_merged_model() {
    // #1801 sub-case 1: the policy `--api` update handler unconditionally
    // validates the effective merged model via `from_patch` on the already
    // loaded `__existing` row (zero extra query), independent of the knob.
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", policy = PostPolicy },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let start = generated
        .find("async fn post_api_update")
        .expect("policy update handler must be generated");
    let rest = &generated[start..];
    let end = rest
        .find("fn __autumn_route_info_post_api_update")
        .unwrap_or(rest.len());
    let section = &rest[..end];

    assert!(
        section.contains("from_patch (& __existing"),
        "policy update handler must validate the merged model via from_patch on \
         the loaded __existing row (zero extra query): {section}"
    );
    let from_patch_at = section
        .find("from_patch")
        .expect("policy update handler must validate the merged model via from_patch");
    // The merged validation must run after the policy gate (403) so ordering
    // stays 404 -> 403 -> patch-422 -> merged-422.
    let policy_at = section
        .find("__check_policy_update_payload_scoped")
        .expect("policy update handler must run the scoped policy check");
    assert!(
        policy_at < from_patch_at,
        "merged-model validation must run after the policy check: {section}"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_api_policy_create_validates_before_persist() {
    // #1253 AC: the policy-backed create branch validates before persisting
    // so authorization and validation both run.
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", policy = PostPolicy },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let start = generated
        .find("async fn post_api_create")
        .expect("create handler must be generated");
    let rest = &generated[start..];
    let end = rest
        .find("fn __autumn_route_info_post_api_create")
        .unwrap_or(rest.len());
    let section = &rest[..end];

    let validate_at = section
        .find("MaybeValidate")
        .expect("policy create handler must validate the payload");
    let save_at = section
        .find("repo . save")
        .expect("policy create handler must save");
    assert!(
        validate_at < save_at,
        "policy create must validate before persisting: {section}"
    );
}

#[test]
fn parse_repo_args_with_primary_reads() {
    let tokens: proc_macro2::TokenStream = "Post, primary_reads".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert!(
        config.primary_reads,
        "primary_reads must pin generated reads to the primary pool"
    );
}

#[test]
fn parse_repo_args_primary_reads_defaults_off() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(
        !config.primary_reads,
        "reads route to the replica by default"
    );
}

#[test]
fn parse_repo_args_validate_on_update_fetch() {
    // #1801: `validate_on_update = fetch` opts the no-hooks blind update
    // path into merged-model validation.
    let tokens: proc_macro2::TokenStream = "Post, validate_on_update = fetch".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(
        config.validate_on_update_fetch,
        "validate_on_update = fetch must set validate_on_update_fetch"
    );
}

#[test]
fn parse_repo_args_validate_on_update_defaults_off() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(
        !config.validate_on_update_fetch,
        "the blind update path skips merged validation by default"
    );
}

#[test]
fn parse_repo_args_validate_on_update_rejects_unknown_mode() {
    // Only the bare ident `fetch` is a valid value.
    let tokens: proc_macro2::TokenStream = "Post, validate_on_update = eager".parse().unwrap();
    let err = parse_repo_args(tokens)
        .err()
        .expect("unknown mode must be rejected");
    assert!(
        err.to_string().contains("validate_on_update"),
        "error must name the knob: {err}"
    );
}

#[test]
fn parse_repo_args_rejects_validate_on_update_fetch_with_no_upsert_trait() {
    // #1801: `validate_on_update = fetch` emits `from_patch` on the generated
    // update draft, but `no_upsert_trait` repositories have no such scaffold.
    // The combination must be rejected at parse time rather than producing a
    // downstream compile error.
    let tokens: proc_macro2::TokenStream = "Post, validate_on_update = fetch, no_upsert_trait"
        .parse()
        .unwrap();
    let err = parse_repo_args(tokens)
        .err()
        .expect("fetch validation with no_upsert_trait must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("validate_on_update") && msg.contains("no_upsert_trait"),
        "error must name both knobs: {err}"
    );
}

#[test]
fn parse_repo_args_without_hooks() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert!(config.hooks_type.is_none());
}

#[test]
fn parse_repo_args_with_table_and_hooks() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, table = "blog_posts", hooks = PostHooks"#.parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert_eq!(config.table_name, "blog_posts");
    assert_eq!(
        config
            .hooks_type
            .as_ref()
            .map(std::string::ToString::to_string),
        Some("PostHooks".to_string())
    );
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_with_api() {
    let tokens: proc_macro2::TokenStream = r#"Post, api = "/api/posts""#.parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert_eq!(config.api_path.as_deref(), Some("/api/posts"));
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_with_mcp() {
    let tokens: proc_macro2::TokenStream = r#"Post, api = "/api/posts", mcp"#.parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(
        config.mcp_expose,
        Some(McpExpose::All),
        "bare `mcp` exposes all five CRUD routes"
    );
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_with_mcp_read() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", mcp = "read""#.parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(
        config.mcp_expose,
        Some(McpExpose::Read),
        "`mcp = \"read\"` exposes only list/get"
    );
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_mcp_defaults_off() {
    let tokens: proc_macro2::TokenStream = r#"Post, api = "/api/posts""#.parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.mcp_expose, None, "no `mcp` key => no MCP exposure");
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_rejects_unknown_mcp_mode() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", mcp = "write""#.parse().unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("unknown mcp mode must be rejected");
    };
    assert!(
        err.to_string().contains("read"),
        "error must name the accepted forms: {err}"
    );
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_rejects_duplicate_mcp() {
    // `mcp = "read", mcp` must not silently escalate a read-only opt-in
    // to full write exposure via last-write-wins (nor silently narrow in
    // the reverse order).
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", mcp = "read", mcp"#.parse().unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("duplicate mcp keys must be rejected");
    };
    assert!(
        err.to_string().contains("duplicate"),
        "error must call out the duplicate key: {err}"
    );
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_mcp_bool_gets_tailored_error() {
    // The natural guess coming from `#[api_doc(mcp = false)]` — the error
    // must name the forms that exist instead of syn's generic
    // "expected string literal".
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", mcp = false"#.parse().unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("mcp = false must be rejected");
    };
    assert!(
        err.to_string().contains("mcp takes no boolean"),
        "error must name the accepted forms: {err}"
    );
}

#[test]
fn parse_repo_args_mcp_requires_api() {
    let tokens: proc_macro2::TokenStream = "Post, mcp".parse().unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("mcp without api = \"/path\" generates no routes and must be rejected");
    };
    assert!(
        err.to_string().contains("api"),
        "error must point at the missing api key: {err}"
    );
}

#[test]
fn a_repository_publishes_the_models_its_delete_writes() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    for level in 0..4 {
        assert!(
            generated.contains(&format!("const __AUTUMN_CASCADE_{level}")),
            "{generated}"
        );
        assert!(
            generated.contains(&format!("Post :: DEPENDENT_CASCADE_{level}")),
            "with no `dependent(..)` clause the model's own levels are used: {generated}"
        );
    }
}

#[test]
fn a_dependent_clause_names_its_child_models() {
    let generated = repository_macro(
        quote! {
            Post,
            dependent(PgCommentRepository, fk = "post_id", on_delete = destroy),
            dependent(PgLikeRepository, fk = "post_id", on_delete = nullify),
            dependent(PgAuditRepository, fk = "post_id", on_delete = restrict)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("PgCommentRepository :: __AUTUMN_MODEL_IDENT"),
        "{generated}"
    );
    assert!(
        generated.contains("PgCommentRepository :: __AUTUMN_CASCADE_0"),
        "destroy runs the child's own cascade: {generated}"
    );
    assert!(
        generated.contains("PgLikeRepository :: __AUTUMN_MODEL_IDENT"),
        "nullify writes the child: {generated}"
    );
    assert!(
        !generated.contains("PgLikeRepository :: __AUTUMN_CASCADE"),
        "{generated}"
    );
    assert!(
        !generated.contains("PgAuditRepository :: __AUTUMN_MODEL_IDENT"),
        "restrict writes nothing: {generated}"
    );
}

#[test]
fn a_later_destroy_clause_keeps_the_childs_own_cascade() {
    // `nullify` first, `destroy` second, one child. The runtime runs both,
    // so the child's own cascade must be listed.
    let generated = repository_macro(
        quote! {
            Post,
            dependent(PgCommentRepository, fk = "post_id", on_delete = nullify),
            dependent(PgCommentRepository, fk = "editor_id", on_delete = destroy)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("PgCommentRepository :: __AUTUMN_CASCADE_0"),
        "{generated}"
    );
}

#[test]
fn a_qualified_path_is_never_taken_for_the_repository_itself() {
    // `plugin::PgCommentRepository` can be another repository with the same
    // name. A macro cannot resolve paths, so it keeps the leg: a missed
    // model would be a hole, a kept leg only refuses a governed delete.
    let generated = repository_macro(
        quote! {
            Comment,
            dependent(plugin::PgCommentRepository, fk = "parent_id", on_delete = destroy)
        },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("plugin :: PgCommentRepository :: __AUTUMN_MODEL_IDENT"),
        "{generated}"
    );
    assert!(
        generated.contains("plugin :: PgCommentRepository :: __AUTUMN_CASCADE_0"),
        "{generated}"
    );
}

#[test]
fn a_repository_that_cascades_into_itself_does_not_name_itself() {
    let generated = repository_macro(
        quote! {
            Comment,
            dependent(PgCommentRepository, fk = "parent_id", on_delete = destroy)
        },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    assert!(
        !generated.contains("PgCommentRepository :: __AUTUMN_CASCADE"),
        "{generated}"
    );
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_with_grant() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", mcp, grant = crate::grants::PostEditor"#
            .parse()
            .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    let grant = config.grant.expect("grant is parsed");
    assert_eq!(
        quote! { #grant }.to_string(),
        "crate :: grants :: PostEditor"
    );
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_rejects_grant_without_mcp() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", grant = PostEditor"#.parse().unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("a grant with no MCP tools governs nothing and must be rejected");
    };
    assert!(err.to_string().contains("mcp"), "{err}");
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_rejects_a_duplicate_grant() {
    let tokens: proc_macro2::TokenStream = r#"Post, api = "/api/posts", mcp, grant = A, grant = B"#
        .parse()
        .unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("two grants must be rejected");
    };
    assert!(err.to_string().contains("duplicate"), "{err}");
}

#[cfg(feature = "api")]
#[test]
fn a_granted_repository_governs_every_mcp_tool_it_generates() {
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", mcp, grant = PostEditor },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert_eq!(
        generated
            .matches("agent_authority : :: core :: option :: Option :: Some (&")
            .count(),
        5,
        "list/get/create/update/delete each carry the authority"
    );
    assert_eq!(
        generated.matches("AgentAuthorityDescriptor").count(),
        5,
        "each authority is registered for the manifest"
    );
    assert_eq!(
        generated.matches("PostEditor . allows_write (").count(),
        1,
        "the writes are const-checked against the grant, once"
    );
    assert!(
        generated.contains("PostEditor . allows_write (PgPostRepository :: __AUTUMN_MODEL_IDENT)"),
        "the write subject is the model ident: {generated}"
    );
    assert_eq!(
        generated
            .matches(
                "PostEditor . allows_writes_all (PgPostRepository :: __AUTUMN_CASCADE_3 . models)"
            )
            .count(),
        1,
        "the delete tool is checked against its cascade"
    );
}

#[cfg(feature = "api")]
#[test]
fn a_granted_read_only_repository_has_no_write_assertion() {
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", mcp = "read", grant = PostEditor },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert_eq!(generated.matches("AgentAuthorityDescriptor").count(), 2);
    assert_eq!(generated.matches("allows_write").count(), 0);
}

#[test]
fn an_ungranted_repository_emits_no_authority() {
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", mcp },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert_eq!(generated.matches("AgentAuthority").count(), 0);
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_mcp_flags_all_five_crud_api_docs() {
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", mcp },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert_eq!(
        generated.matches("mcp_tool : true").count(),
        5,
        "bare `mcp` must flag list/get/create/update/delete"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_macro_mcp_read_flags_only_reads() {
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", mcp = "read" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert_eq!(
        generated.matches("mcp_tool : true").count(),
        2,
        "`mcp = \"read\"` must flag only list/get"
    );
    assert_eq!(
        generated.matches("mcp_tool : false").count(),
        3,
        "create/update/delete must be explicitly off in read mode"
    );
}

#[test]
fn repository_macro_without_mcp_emits_no_flags() {
    let generated = repository_macro(
        quote! { Post, api = "/api/posts" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert_eq!(
        generated.matches("mcp_tool : true").count(),
        0,
        "no `mcp` key => nothing opted in"
    );
}

#[cfg(feature = "api")]
#[test]
fn policy_repository_api_replays_after_generated_policy_checks() {
    let generated = repository_macro(
        quote! { Post, api = "/api/posts", policy = PostPolicy },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("__replay_response"),
        "policy-backed repository routes must consume cached replays after policy checks: {generated}"
    );
    assert!(
        generated.contains("IdempotencyReplayOr"),
        "policy-backed repository mutations need a response wrapper for post-policy replay: {generated}"
    );
    assert!(
        generated.contains("__replay_metadata")
            && generated.contains("repository.delete.record")
            && generated.contains("InnerWithReplayMetadata"),
        "policy-backed delete retries must carry the deleted record so policy checks can run before replay: {generated}"
    );
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_with_hooks_and_api() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, hooks = PostHooks, api = "/api/v1/posts""#.parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert!(config.hooks_type.is_some());
    assert_eq!(config.api_path.as_deref(), Some("/api/v1/posts"));
}

#[test]
fn parse_repo_args_without_api() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(config.api_path.is_none());
}

#[test]
fn hooked_repository_without_commit_hooks_uses_ordinary_hooks_only() {
    let output = repository_macro(
        quote! { Post, hooks = PostHooks },
        quote! { pub trait PostRepository {} },
    );
    let generated = output.to_string();

    assert!(
        generated.contains("self . hooks . before_create")
            && generated.contains("self . hooks . after_create")
            && generated.contains("self . hooks . before_update")
            && generated.contains("self . hooks . after_update"),
        "ordinary hooks should still be generated: {generated}"
    );
    assert!(
        !generated.contains("enqueue_repository_commit_hook")
            && !generated.contains("RepositoryCommitHookDescriptor")
            && !generated.contains("__autumn_register_repository_commit_hooks"),
        "ordinary hooks must not require or dispatch through the durable commit-hook queue: {generated}"
    );
}

fn durable_hook_repository_tokens() -> String {
    repository_macro(
        quote! { Post, hooks = PostHooks, commit_hooks = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string()
}

#[test]
fn hooked_repository_commit_hooks_register_durable_runner_when_opted_in() {
    let generated = durable_hook_repository_tokens();

    assert!(
        generated.contains("IdempotencyContext"),
        "generated commit-hook repositories must extract the request idempotency context: {generated}"
    );
    assert!(
        generated.contains("ctx . set_idempotency_key"),
        "generated commit-hook repositories must seed MutationContext with the scoped idempotency key: {generated}"
    );
    assert!(
        generated.contains("ctx . idempotency_key . as_deref ()"),
        "generated commit-hook rows must use the scoped idempotency key for durable dedupe: {generated}"
    );
    assert!(
        generated.contains("next_mutation_discriminator"),
        "generated commit-hook rows must include a per-mutation idempotency discriminator: {generated}"
    );
    assert!(
        generated.contains("enqueue_repository_commit_hook_pending_on_conn"),
        "generated repositories must durably stage after_*_commit hooks before the mutation commits: {generated}"
    );
    assert!(
        generated.contains("finalize_repository_commit_hook_after_hook"),
        "generated repositories must only make staged after_*_commit hooks dispatchable after regular after hooks succeed: {generated}"
    );
    assert!(
        generated.contains("mark_repository_commit_hook_after_hook_failed"),
        "generated repositories must mark staged after_*_commit hooks non-dispatchable when regular after hooks fail: {generated}"
    );
    assert!(
        generated.contains("RepositoryCommitHookDescriptor"),
        "generated repositories must register hook runners at link time: {generated}"
    );
    assert!(
        !generated.contains("register_after_commit"),
        "generated after_*_commit hooks must not use the process-local callback registry"
    );
    assert!(
        generated.contains("module_path ! ()"),
        "durable hook handler keys must include the repository module path to avoid cross-module runner collisions: {generated}"
    );
    assert!(
        generated.contains("env ! (\"CARGO_PKG_NAME\")"),
        "durable hook handler keys should include a stable package/table/model identity: {generated}"
    );
    assert!(
        generated.contains("__autumn_commit_hook_to_value")
            && generated.contains("__autumn_commit_hook_from_value"),
        "generated repository hook runners must use the framework's full-fidelity record codec: {generated}"
    );
    assert!(
        !generated.contains("serde_json :: from_value (__record)"),
        "generated repository hook runners must not rehydrate records through public serde JSON: {generated}"
    );
    assert!(
        !generated.contains("self . hooks . after_create (& mut ctx , & record) . await ?"),
        "after_create errors must be reported without rolling back the inserted record: {generated}"
    );
    assert!(
        !generated.contains("self . hooks . after_update (& mut ctx , & record) . await ?"),
        "after_update errors must be reported without rolling back the updated record: {generated}"
    );
}

#[test]
fn hooked_repository_commit_hook_post_commit_failures_are_idempotency_cacheable() {
    let generated = durable_hook_repository_tokens();

    assert!(
        generated.contains("__cache_committed_error_response (__autumn_error)"),
        "post-commit hook failures must be marked cacheable so idempotent retries do not duplicate the committed mutation: {generated}"
    );
    assert!(
        generated
            .contains("failed to finalize repository create commit hook after mutation commit; failing request closed")
            && generated.contains(
                "failed to finalize repository update commit hook after mutation commit; failing request closed"
            ),
        "post-commit finalization failures should be logged as fail-closed outcomes: {generated}"
    );
}

#[test]
fn hooked_repository_create_commit_hooks_finalize_after_regular_after_hook() {
    let generated = durable_hook_repository_tokens();

    let create_stage = generated
        .find(
            "\"create\" , ctx . idempotency_key . as_deref () , __autumn_commit_hook_discriminator . as_deref () , & ctx , & __autumn_commit_hook_record",
        )
        .expect("create commit hook staging should use the encoded record");
    let create_after = generated
        .find("self . hooks . after_create (& mut ctx , & record)")
        .expect("after_create hook should still be generated");
    let create_drop_conn = generated
        .find(":: core :: mem :: drop (conn)")
        .expect("create path should release the repository connection before after/finalize");
    let create_finalize = generated
        .find(
            "finalize_repository_commit_hook_after_hook (& self . pool , & __autumn_commit_hook_id",
        )
        .expect("create commit hook should be finalized after after_create succeeds");
    assert!(
        create_stage < create_after,
        "create commit hook rows must be staged inside the mutation transaction: {generated}"
    );
    assert!(
        create_stage < create_drop_conn && create_drop_conn < create_after,
        "create path must release its checked-out connection before after_create/finalize checks out from the pool: {generated}"
    );
    assert!(
        create_after < create_finalize,
        "after_create_commit dispatch must see the finalized MutationContext from after_create: {generated}"
    );
    let create_failure_mark = generated
        .find("mark_repository_commit_hook_after_hook_failed")
        .expect("after_create failure path should mark the staged row as non-dispatchable");
    let create_cancel = generated
        .find("__autumn_pending_heartbeat . cancel ()")
        .expect("after_create path should cancel the pending heartbeat");
    assert!(
        generated.contains("catch_repository_after_hook_unwind")
            && generated.contains(":: std :: panic :: resume_unwind")
            && generated.contains("after_create panicked")
            && generated.contains("__cache_committed_error_response"),
        "idempotent after_create panics must cache a committed error while non-idempotent calls still unwind: {generated}"
    );
    assert!(
        create_failure_mark < create_cancel,
        "after_create failure must mark the staged row before canceling its heartbeat: {generated}"
    );
}

#[test]
fn hooked_repository_update_commit_hooks_finalize_after_regular_after_hook() {
    let generated = durable_hook_repository_tokens();

    let update_stage = generated
        .find(
            "\"update\" , ctx . idempotency_key . as_deref () , __autumn_commit_hook_discriminator . as_deref () , & ctx , & __autumn_commit_hook_record",
        )
        .expect("update commit hook staging should use the encoded record");
    let update_after = generated
        .find("self . hooks . after_update (& mut ctx , & record)")
        .expect("after_update hook should still be generated");
    let update_drop_conn = generated[update_stage..update_after]
        .find(":: core :: mem :: drop (conn)")
        .map(|idx| update_stage + idx)
        .expect("update path should release the repository connection before after/finalize");
    let update_finalize = generated
        .rfind(
            "finalize_repository_commit_hook_after_hook (& self . pool , & __autumn_commit_hook_id",
        )
        .expect("update commit hook should be finalized after after_update succeeds");
    assert!(
        update_stage < update_after,
        "update commit hook rows must be staged inside the mutation transaction: {generated}"
    );
    assert!(
        update_stage < update_drop_conn && update_drop_conn < update_after,
        "update path must release its checked-out connection before after_update/finalize checks out from the pool: {generated}"
    );
    assert!(
        update_after < update_finalize,
        "after_update_commit dispatch must see the finalized MutationContext from after_update: {generated}"
    );
    let update_failure_mark = generated[update_after..]
        .find("mark_repository_commit_hook_after_hook_failed")
        .map(|idx| update_after + idx)
        .expect("after_update failure path should mark the staged row as non-dispatchable");
    let update_cancel = generated[update_after..]
        .find("__autumn_pending_heartbeat . cancel ()")
        .map(|idx| update_after + idx)
        .expect("after_update path should cancel the pending heartbeat");
    assert!(
        update_failure_mark < update_cancel,
        "after_update failure must mark the staged row before canceling its heartbeat: {generated}"
    );
    assert!(
        generated.contains("after_update panicked")
            && generated.contains("__cache_committed_error_response")
            && generated.contains(":: std :: panic :: resume_unwind"),
        "idempotent after_update panics must cache a committed error while non-idempotent calls still unwind: {generated}"
    );
}

#[test]
fn hooked_repository_delete_commit_hooks_lock_and_check_deleted_count() {
    let generated = durable_hook_repository_tokens();

    let delete_start = generated
        .find("MutationOp :: Delete")
        .expect("delete path should still be generated");
    let delete_generated = &generated[delete_start..];
    // The delete path now locks the row through the `maybe_for_update!`
    // backend seam (`FOR UPDATE` on Postgres, a plain read on `SQLite`)
    // instead of a bare `.for_update()` chain. The lock must still be
    // applied to the load that precedes `before_delete`.
    let delete_lock = delete_generated
        .find("maybe_for_update ! (load_query . select (Post :: as_select ()))")
        .expect("delete path should lock the row (maybe_for_update! seam) before before_delete");
    let before_delete = delete_generated
        .find("before_delete")
        .expect("before_delete hook should still be generated");
    assert!(
        delete_lock < before_delete,
        "delete path must lock the row before invoking before_delete: {generated}"
    );
    assert!(
        generated.contains("let __autumn_deleted =")
            && generated.contains("if __autumn_deleted == 0"),
        "delete path must not enqueue after_delete_commit when no row was deleted: {generated}"
    );
}

#[test]
fn hooked_repository_versioned_save_many_writes_history_before_extending_results() {
    let generated = repository_macro(
        quote! { Post, hooks = PostHooks, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let save_many_pos = generated
        .find("let inputs_ref = & inputs")
        .expect("hooked save_many should keep a reference to prepared inputs");
    let section = &generated[save_many_pos..];
    let insert_pos = section
        .find("let chunk_inserted =")
        .expect("hooked save_many should insert chunks");
    let history_pos = section
        .find("Self :: __autumn_history_flush")
        .expect("hooked versioned save_many must write create history");
    let extend_pos = section
        .find("inserted . extend (chunk_inserted)")
        .expect("hooked save_many should extend inserted results");

    assert!(
        insert_pos < history_pos && history_pos < extend_pos,
        "hooked versioned save_many must record history for each inserted record before moving chunk results: {section}"
    );
    assert!(
        section.contains(
            "ctx . actor . as_ref () . map (:: autumn_web :: auth :: PrincipalId :: as_str)"
        ),
        "hooked versioned save_many history should use the per-record MutationContext: {section}"
    );
}

/// The version-history actor is only read as `&str`, so both the hooked
/// (`ctx.actor`) and non-hooked (`Current::actor()`) paths borrow it and
/// fall back to the `&'static` `SYSTEM_ACTOR` — no per-write `String`.
#[test]
fn versioned_history_actor_is_borrowed_not_reallocated() {
    for (args, actor_source) in [
        (
            quote! { Post, versioned = true },
            "let __vh_actor_scoped : :: core :: option :: Option < :: autumn_web :: auth :: PrincipalId > = :: autumn_web :: current :: Current :: actor () ;",
        ),
        (
            quote! { Post, hooks = PostHooks, versioned = true },
            "let __vh_actor : & str = ctx . actor . as_ref () . map (:: autumn_web :: auth :: PrincipalId :: as_str)",
        ),
    ] {
        let generated = repository_macro(args, quote! { pub trait PostRepository {} }).to_string();
        assert!(generated.contains("append_version_history"), "{generated}");
        assert!(
            !generated.contains("SYSTEM_ACTOR . to_string ()"),
            "the SYSTEM_ACTOR fallback must stay a &'static str: {generated}"
        );
        assert!(
            !generated.contains("ctx . actor . clone ()"),
            "the hooked actor must be borrowed from ctx: {generated}"
        );
        assert!(
            !generated.contains("__vh_actor . as_str ()"),
            "the actor binding is already a &str: {generated}"
        );
        assert!(
            generated.contains(
                ". unwrap_or (:: autumn_web :: version_history :: VersionEntry :: SYSTEM_ACTOR) ;"
            ),
            "the actor must still fall back to SYSTEM_ACTOR: {generated}"
        );
        assert!(
            generated.contains("actor : __vh_actor ,"),
            "the version-history write must take the borrowed actor: {generated}"
        );
        assert!(
            generated.contains(actor_source),
            "the actor must be read from `{actor_source}`: {generated}"
        );
    }
}

#[test]
fn hooked_commit_repository_versioned_save_many_writes_history_before_enqueuing_hooks() {
    let generated = repository_macro(
        quote! { Post, hooks = PostHooks, commit_hooks = true, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let save_many_pos = generated
        .find("let (inserted_records , hook_infos , global_indices)")
        .expect("commit-hook save_many should collect inserted records and hook metadata");
    let section = &generated[save_many_pos..];
    let insert_pos = section
        .find("let chunk_inserted =")
        .expect("commit-hook save_many should insert chunks");
    let history_pos = section
        .find("Self :: __autumn_history_flush")
        .expect("commit-hook versioned save_many must write create history");
    let enqueue_pos = section
        .find("enqueue_repository_commit_hooks_pending_bulk_on_conn")
        .expect("commit-hook save_many should enqueue create hooks");

    assert!(
        insert_pos < history_pos && history_pos < enqueue_pos,
        "commit-hook versioned save_many must record history inside the mutation transaction before hook enqueue: {section}"
    );
}

#[test]
fn delete_many_queues_commit_hooks_once_for_each_batch() {
    for attr in [
        quote! { Post, hooks = PostHooks, commit_hooks = true },
        quote! { Post, hooks = PostHooks, commit_hooks = true, soft_delete, tenant_scoped },
        quote! { Post, hooks = PostHooks, commit_hooks = true, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy) },
    ] {
        let generated = repository_macro(attr, quote! { pub trait PostRepository {} }).to_string();
        let section = delete_many_section(&generated);
        // `delete_many` has a body with the run-time cascade and one without.
        for body in section
            .split("chunk_rows")
            .filter(|b| b.contains("before_delete"))
        {
            let veto = body.find("before_delete").expect("root hook");
            let push = body.find("__autumn_queued . push").expect("collected");
            let enqueue = body
                .find("enqueue_repository_commit_hooks_bulk_on_conn")
                .expect("delete_many must queue its commit hooks in one statement");
            assert!(
                veto < push && push < enqueue,
                "a batch is queued after its before_delete hooks: {body}"
            );
        }
        assert!(
            section.contains("enqueue_repository_commit_hooks_bulk_on_conn")
                && !section.contains("enqueue_repository_commit_hook_on_conn"),
            "delete_many must not queue one hook for each row: {section}"
        );
    }

    let plain = repository_macro(
        quote! { Post, hooks = PostHooks },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_many_section(&plain);
    assert!(
        section.contains("before_delete") && !section.contains("enqueue_repository"),
        "without commit_hooks nothing is queued: {section}"
    );
}

#[test]
fn hooked_repository_versioned_delete_many_writes_history() {
    let generated = repository_macro(
        quote! { Post, hooks = PostHooks, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let delete_many_pos = generated
        .find("async fn delete_many")
        .expect("hooked repository should implement delete_many");
    let section = &generated[delete_many_pos..];

    let history_pos = section
        .find("Self :: __autumn_history_flush")
        .expect("hooked versioned delete_many must write delete history");

    let delete_pos = section
        .find("diesel :: delete")
        .or_else(|| section.find("diesel :: update"))
        .expect("hooked versioned delete_many must delete/update records");

    assert!(
        delete_pos < history_pos,
        "hooked versioned delete_many must record history after database deletion/update: {section}"
    );
}

// ── #1369: dependent destroy/nullify ───────────────────────────

/// Helper: slice the generated `delete_by_id` trait-impl body (up to the
/// next `async fn`) so assertions target the parent delete path, not the
/// always-generated `__autumn_apply_dependent_on_conn` helper.
fn delete_by_id_section(generated: &str) -> &str {
    let start = generated
        .find("async fn delete_by_id")
        .expect("repository must generate delete_by_id");
    let rest = &generated[start + "async fn delete_by_id".len()..];
    let end = rest.find("async fn ").unwrap_or(rest.len());
    &rest[..end]
}

/// Helper: slice the generated `delete_many` trait-impl body (up to the next
/// `async fn`) so assertions target the bulk delete path.
fn delete_many_section(generated: &str) -> &str {
    let start = generated
        .find("async fn delete_many")
        .expect("repository must generate delete_many");
    let rest = &generated[start + "async fn delete_many".len()..];
    let end = rest.find("async fn ").unwrap_or(rest.len());
    &rest[..end]
}

/// Helper: slice the generated `update` trait-impl body (up to the next
/// `async fn`) so assertions target the single-record update path. Anchors
/// on `async fn update (` so it does not match `async fn update_many (`.
fn update_section(generated: &str) -> &str {
    let needle = "async fn update (";
    let start = generated
        .find(needle)
        .expect("repository must generate update");
    let rest = &generated[start + needle.len()..];
    let end = rest.find("async fn ").unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn repository_macro_write_rmw_uses_immediate_transaction_and_reads_stay_deferred() {
    // #1996 item 3: the write read-modify-write paths (with_lock, update,
    // delete_by_id) open the write lock up front through
    // `scoped_immediate_transaction` (BEGIN IMMEDIATE on SQLite; the
    // unchanged deferred `scoped_transaction` on Postgres). Read paths never
    // take a write transaction, and the deferred primitive is still used by
    // non-RMW writes (save/bulk), so the seam is not a blanket swap.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    // with_lock is the canonical pessimistic write RMW.
    let wl_start = generated
        .find("pub async fn with_lock")
        .expect("repository must generate with_lock");
    let with_lock = &generated[wl_start..];
    assert!(
        with_lock.contains("scoped_immediate_transaction"),
        "with_lock must route through the immediate write transaction: {with_lock}"
    );

    // update is an RMW write (load + mutate) → immediate.
    let update = update_section(&generated);
    assert!(
        update.contains("scoped_immediate_transaction"),
        "update must route through the immediate write transaction: {update}"
    );

    // A dependent-cascade delete_by_id opens a write transaction (load →
    // cascade children → parent DELETE); it must be immediate too. (A plain
    // delete is a single atomic DELETE with no transaction, so there is
    // nothing to make immediate there.)
    let dep = repository_macro(
        quote! { Post, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let delete = delete_by_id_section(&dep);
    assert!(
        delete.contains("scoped_immediate_transaction"),
        "dependent delete_by_id must route through the immediate write transaction: {delete}"
    );

    // Read path stays off the write-lock primitive: find_by_id opens no
    // immediate transaction.
    let find_start = generated
        .find("async fn find_by_id")
        .expect("repository must generate find_by_id");
    let rest = &generated[find_start + "async fn find_by_id".len()..];
    let find_by_id = &rest[..rest.find("async fn ").unwrap_or(rest.len())];
    assert!(
        !find_by_id.contains("scoped_immediate_transaction"),
        "find_by_id (read) must not open an immediate write transaction: {find_by_id}"
    );

    // The deferred primitive is still present (save/bulk insert paths keep
    // it) — the write-RMW adoption is targeted, not a blanket rename.
    assert!(
        generated.contains(":: scoped_transaction"),
        "non-RMW write paths (save/bulk) must keep the deferred scoped_transaction"
    );
}

/// Helper: slice the `Destroy` match arm of the generated
/// `__autumn_apply_dependent_on_conn` helper, bounded to the helper method
/// (which ends right before the always-generated `pub fn on_primary`), so
/// assertions don't accidentally match the repository's OWN broadcast /
/// commit-hook codegen emitted elsewhere in the output.
fn dependent_helper_body(generated: &str) -> &str {
    // Anchor on the method *definition* — the bare name also appears at the
    // parent's cascade *call* site inside `delete_by_id`. Bound to the method
    // (it ends right before the always-generated `pub fn on_primary`).
    let hstart = generated
        .find("pub fn __autumn_apply_dependent_on_conn")
        .expect("dependent-apply helper definition present");
    let hrest = &generated[hstart..];
    let hend = hrest.find("pub fn on_primary").unwrap_or(hrest.len());
    &hrest[..hend]
}

fn dependent_destroy_arm(generated: &str) -> &str {
    let helper = dependent_helper_body(generated);
    let destroy_at = helper
        .find("DependentAction :: Destroy")
        .expect("destroy arm present");
    &helper[destroy_at..]
}

/// The `Restrict` match arm, bounded to before the `Nullify` arm so
/// assertions don't leak into the other arms.
fn dependent_restrict_arm(generated: &str) -> &str {
    let helper = dependent_helper_body(generated);
    let start = helper
        .find("DependentAction :: Restrict")
        .expect("restrict arm present");
    let arm = &helper[start..];
    let end = arm.find("DependentAction :: Nullify").unwrap_or(arm.len());
    &arm[..end]
}

#[test]
fn parse_repo_args_parses_dependent_destroy() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy)"#
            .parse()
            .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.dependents.len(), 1, "one dependent spec expected");
    let dep = &config.dependents[0];
    assert_eq!(dep.fk, "post_id");
    assert_eq!(dep.action, DependentAction::Destroy);
    let child_repo = &dep.child_repo;
    assert_eq!(
        quote! { #child_repo }.to_string(),
        "PgCommentRepository",
        "child repo path must be captured"
    );
}

#[test]
fn parse_repo_args_parses_all_dependent_actions_and_multiple_specs() {
    let tokens: proc_macro2::TokenStream = r#"Post,
        dependent(PgCommentRepository, fk = "post_id", on_delete = destroy),
        dependent(PgVoteRepository, fk = "post_id", on_delete = delete_all),
        dependent(PgBookmarkRepository, fk = "post_id", on_delete = nullify),
        dependent(PgAwardRepository, fk = "post_id", on_delete = restrict)"#
        .parse()
        .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    let actions: Vec<DependentAction> = config.dependents.iter().map(|d| d.action).collect();
    assert_eq!(
        actions,
        vec![
            DependentAction::Destroy,
            DependentAction::DeleteAll,
            DependentAction::Nullify,
            DependentAction::Restrict,
        ],
        "all four actions parse and preserve declared order"
    );
}

#[test]
fn parse_repo_args_rejects_unknown_dependent_action() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, dependent(PgCommentRepository, fk = "post_id", on_delete = explode)"#
            .parse()
            .unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("unknown action must be rejected");
    };
    assert!(
        err.to_string().contains("unknown dependent action"),
        "error should name the bad action: {err}"
    );
}

#[test]
fn parse_repo_args_dependent_requires_fk() {
    let tokens: proc_macro2::TokenStream =
        r"Post, dependent(PgCommentRepository, on_delete = destroy)"
            .parse()
            .unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("missing fk must be rejected");
    };
    assert!(
        err.to_string().contains("fk"),
        "error should mention fk: {err}"
    );
}

#[test]
fn parse_repo_args_dependents_default_empty() {
    let config = parse_repo_args("Post".parse().unwrap()).unwrap();
    assert!(
        config.dependents.is_empty(),
        "no dependents unless declared (AC7: default unchanged)"
    );
}

#[test]
fn repository_macro_always_generates_dependent_helper() {
    // The connection-taking helper is generated for every repository so the
    // parent side only needs the child repository *type*.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(
        generated.contains("__autumn_apply_dependent_on_conn"),
        "every repository must expose the dependent-apply helper"
    );
    assert!(
        generated.contains("DependentAction"),
        "helper must match on the DependentAction enum"
    );
}

#[test]
fn repository_macro_without_dependents_delete_by_id_dispatches_at_runtime() {
    // #1738: with no repository-attribute `dependent(...)`, delete_by_id no
    // longer calls the cascade helper directly at compile time; instead it
    // consults the model's runtime `dependents()` (empty for a model with no
    // `#[has_many(dependent = ...)]`, so the plain delete path runs). The
    // compile-time `__autumn_apply_dependent_on_conn` call site is gone.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = delete_by_id_section(&generated);
    assert!(
        !section.contains("__autumn_apply_dependent_on_conn"),
        "delete_by_id must not emit a compile-time cascade call when no \
         dependent(...) is declared: {section}"
    );
    assert!(
        section.contains("dependents") && section.contains("AutumnDependents"),
        "delete_by_id must consult the model's runtime dependents() for the \
         model-declared cascade (#1738): {section}"
    );
}

#[test]
fn repository_macro_with_dependents_delete_by_id_does_not_runtime_dispatch() {
    // Precedence (#1738): a repository-attribute `dependent(...)` is the
    // authoritative escape hatch. Its delete_by_id uses the compile-time
    // cascade and must NOT runtime-DRIVE the cascade from the model's
    // `dependents()`. #1788: it MAY reference `dependents()` behind a
    // `cfg!(debug_assertions)` guard purely for the override diagnostic, but
    // it must never bind `__autumn_rt_deps` to drive the cascade (that is the
    // no-repo-attr runtime path only).
    let generated = repository_macro(
        quote! { Post, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_by_id_section(&generated);
    assert!(
        section.contains("__autumn_apply_dependent_on_conn"),
        "repository-attribute delete_by_id must emit the compile-time cascade: {section}"
    );
    assert!(
        !section.contains("__autumn_rt_deps"),
        "repository-attribute delete_by_id must not runtime-DRIVE the cascade \
         from the model's dependents() (repo-attr wins): {section}"
    );
}

#[test]
fn repository_macro_with_dependents_delete_by_id_emits_both_sites_diagnostic() {
    // #1788: when a repository declares `dependent(...)` the repo-attribute
    // cascade is authoritative and any model-side `#[has_many(dependent = ...)]`
    // is silently overridden. Compile-time detection is impossible (the
    // repository macro cannot see the model struct's attributes), so the
    // repo-attr `delete_by_id` branch must splice a debug-only diagnostic: a
    // `cfg!(debug_assertions)`-gated `tracing::warn!` that fires when the model
    // ALSO declared dependents (`Model::dependents()` non-empty). Mirrors the
    // `across_tenants()` debug-warn template; zero-cost in release builds.
    let generated = repository_macro(
        quote! { Post, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_by_id_section(&generated);
    assert!(
        section.contains("debug_assertions"),
        "both-sites diagnostic must be gated on cfg!(debug_assertions): {section}"
    );
    assert!(
        section.contains("AutumnDependents") && section.contains("dependents"),
        "both-sites diagnostic must consult the model's dependents() via the \
         AutumnDependents trait: {section}"
    );
    assert!(
        section.contains("tracing :: warn"),
        "both-sites diagnostic must emit a tracing::warn! for the override: {section}"
    );
}

#[test]
fn repository_macro_without_dependents_delete_many_dispatches_at_runtime() {
    // Codex P1: with no repository-attribute `dependent(...)`, the bulk
    // `delete_many` path must consult the model's runtime `dependents()`
    // (empty for a model with no `#[has_many(dependent = ...)]`, so the plain
    // bulk path runs) instead of emitting a compile-time cascade call. This
    // mirrors the single-record `delete_by_id` runtime dispatch.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = delete_many_section(&generated);
    assert!(
        !section.contains("__autumn_apply_dependent_on_conn"),
        "delete_many must not emit a compile-time cascade call when no \
         dependent(...) is declared: {section}"
    );
    assert!(
        section.contains("dependents") && section.contains("AutumnDependents"),
        "delete_many must consult the model's runtime dependents() for the \
         model-declared bulk cascade (Codex P1): {section}"
    );
}

#[test]
fn repository_macro_with_dependents_delete_many_does_not_runtime_dispatch() {
    // Precedence (Codex P1): a repository-attribute `dependent(...)` is the
    // authoritative escape hatch. Its delete_many uses the compile-time
    // cascade and must NOT also consult the model's runtime dependents().
    let generated = repository_macro(
        quote! { Post, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_many_section(&generated);
    assert!(
        section.contains("__autumn_apply_dependent_on_conn"),
        "repository-attribute delete_many must emit the compile-time cascade: {section}"
    );
    assert!(
        !section.contains("AutumnDependents"),
        "repository-attribute delete_many must not runtime-dispatch (repo-attr wins): {section}"
    );
}

#[test]
fn repository_macro_delete_many_uses_path_and_deleted_not_monotonic_preseed() {
    // Codex round-5-B: the bulk `delete_many` cascade must not use a single
    // monotonic visited set that pre-seeds a batch root before it is deleted —
    // that made an ancestor's cascade skip a still-referenced descendant root and
    // trip an immediate FK. `__autumn_visited` is replaced by two structures: an
    // active-path stack (`__autumn_path`, pushed and popped around each root's own
    // cascade, for cycle-breaking only) and a monotonic `__autumn_deleted` set of
    // rows actually removed. Phase 2 must push the current root onto the path
    // before its mutating cascade, pop it right after, and skip a root already in
    // `__autumn_deleted` — never pre-seed.
    let generated = repository_macro(
        quote! { Node, dependent(PgNodeRepository, fk = "parent_id", on_delete = destroy) },
        quote! { pub trait NodeRepository {} },
    )
    .to_string();
    let section = delete_many_section(&generated);
    assert!(
        section.contains("__autumn_apply_dependent_on_conn"),
        "the bulk delete_many path must cascade dependents: {section}"
    );
    assert!(
        !section.contains("__autumn_visited"),
        "round-5-B: the monotonic pre-seeded visited set must be gone: {section}"
    );
    // Phase 2 brackets each root's own cascade with a path push/pop (cycle-break
    // only) — NOT a monotonic pre-seed.
    assert!(
        section.contains(
            "if __autumn_deleted . contains (& (\"nodes\" , __autumn_pid)) { continue ; } \
             __autumn_path . insert ((\"nodes\" , __autumn_pid)) ;"
        ),
        "round-5-B: Phase 2 must skip an already-cascade-deleted root, then push \
         the current root onto the ACTIVE path before its cascade: {section}"
    );
    assert!(
        section.contains("__autumn_path . remove (& (\"nodes\" , __autumn_pid))"),
        "round-5-B: the current bulk root must be popped off the ACTIVE path after \
         its own cascade completes (so it never suppresses a later ancestor): {section}"
    );
}

#[test]
fn repository_macro_delete_many_hooks_roots_between_probe_and_cascade() {
    // #2427: a HOOKED bulk parent runs, in order: the read-only probe pass,
    // each root's `before_delete` (marking the root as hooked), then the
    // mutating cascade. So a `restrict` 409 fires no hook, a parent veto
    // fires no child hook, and a root that is also another root's
    // descendant is hooked once (the leaf skips the marked root's hook).
    let generated = repository_macro(
        quote! { Node, hooks = NodeHooks, dependent(PgNodeRepository, fk = "parent_id", on_delete = destroy) },
        quote! { pub trait NodeRepository {} },
    )
    .to_string();
    let section = delete_many_section(&generated);
    let probe_pos = section
        .find("DependentAction :: Probe")
        .expect("bulk probe pass present");
    let before_delete_pos = section
        .find("before_delete")
        .expect("root loop fires before_delete");
    let mark_pos = section
        .find("concat ! (\"nodes\" , \"#hooked\")")
        .expect("root loop marks each hooked root");
    let mutating_pos = section
        .find("DependentAction :: Destroy")
        .expect("bulk mutating cascade present");
    assert!(
        probe_pos < before_delete_pos && before_delete_pos < mark_pos && mark_pos < mutating_pos,
        "#2427: order must be probe, root hook, root mark, mutating cascade: {section}"
    );
    // The leaf skips the hook and the commit enqueue for a marked root.
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains("concat ! (\"nodes\" , \"#hooked\")"),
        "#2427: the leaf must skip the hook of a root the bulk loop hooked: {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_delete_cascades_inside_transaction_before_parent_delete() {
    // AC2 + AC6: cascade runs inside a single (immediate, per #1996) write
    // transaction and before the parent DELETE (children removed first → no
    // FK/orphan).
    let generated = repository_macro(
        quote! { Post, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_by_id_section(&generated);
    assert!(
        section.contains("scoped_immediate_transaction"),
        "dependent delete_by_id must open an immediate write transaction (#1996): {section}"
    );
    let cascade_pos = section
        .find("__autumn_apply_dependent_on_conn")
        .expect("dependent delete_by_id must call the cascade helper");
    let parent_delete_pos = section
        .find("diesel :: delete")
        .expect("dependent delete_by_id must issue the parent DELETE");
    assert!(
        cascade_pos < parent_delete_pos,
        "children must be cascaded before the parent DELETE: {section}"
    );
}

#[test]
fn repository_macro_dependent_restrict_probes_before_mutating_actions() {
    // #1369 restrict ordering: even when a mutating dependent (destroy) is
    // declared BEFORE a `restrict` dependent, the generated delete_by_id must
    // run ALL restrict probes before ANY mutating apply call — so a 409 rolls
    // back before a child `before_delete` side effect ever fires.
    let generated = repository_macro(
        quote! {
            Post,
            dependent(PgCommentRepository, fk = "post_id", on_delete = destroy),
            dependent(PgVoteRepository, fk = "post_id", on_delete = delete_all),
            dependent(PgAwardRepository, fk = "post_id", on_delete = restrict),
            dependent(PgBadgeRepository, fk = "post_id", on_delete = restrict)
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_by_id_section(&generated);
    // Every restrict apply call must precede every mutating apply call. The
    // apply calls pass the action as `DependentAction :: <Variant>`.
    let last_restrict = section
        .rfind("DependentAction :: Restrict")
        .expect("restrict apply calls must be emitted");
    let first_mutating = section
        .find("DependentAction :: Destroy")
        .into_iter()
        .chain(section.find("DependentAction :: DeleteAll"))
        .chain(section.find("DependentAction :: Nullify"))
        .min()
        .expect("mutating apply calls must be emitted");
    assert!(
        last_restrict < first_mutating,
        "all restrict probes must be hoisted ahead of the first mutating apply call: {section}"
    );
}

#[test]
fn repository_macro_dependent_helper_restrict_uses_conflict_error() {
    // AC1 + AC5: restrict surfaces a typed 409 Conflict, not a 500.
    let generated = repository_macro(
        quote! { Post, dependent(PgAwardRepository, fk = "post_id", on_delete = restrict) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("conflict_msg"),
        "restrict must produce a typed conflict error"
    );
    assert!(
        generated.contains("dependent_restrict"),
        "restrict must probe for existing children"
    );
    // Non-soft-delete child: the EXISTS probe carries no live filter
    // (a non-soft-delete repository references `deleted_at` nowhere).
    assert!(
        !generated.contains("deleted_at"),
        "a non-soft-delete restrict probe must not filter on deleted_at"
    );
}

#[test]
fn repository_macro_dependent_restrict_live_filter_gated_on_parent_soft() {
    // For a soft-delete child, the restrict EXISTS probe's live filter is
    // gated on the PARENT's delete kind (`__parent_soft`): a soft parent
    // keeps the filter (a logically-gone child shouldn't spuriously 409),
    // but a HARD parent drops it so any physically-present FK-referencing
    // child yields a clean 409 rather than a raw DB 500 on the parent DELETE.
    let generated = repository_macro(
        quote! { Comment, soft_delete, dependent(PgReplyRepository, fk = "comment_id", on_delete = restrict) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let restrict_arm = dependent_restrict_arm(&generated);
    assert!(
        restrict_arm.contains("dependent_restrict"),
        "restrict must probe for existing children: {restrict_arm}"
    );
    // The live filter is a runtime `if __parent_soft { \" AND ...deleted_at.. IS NULL\" } else { \"\" }`.
    assert!(
        restrict_arm.contains("if __parent_soft"),
        "soft-delete restrict probe's live filter must be gated on __parent_soft: {restrict_arm}"
    );
    assert!(
        restrict_arm.contains("deleted_at") && restrict_arm.contains("IS NULL"),
        "the soft-parent branch of the restrict probe must carry the live filter: {restrict_arm}"
    );
}

#[test]
fn repository_macro_dependent_helper_nullify_sets_fk_null() {
    let generated = repository_macro(
        quote! { Post, dependent(PgBookmarkRepository, fk = "post_id", on_delete = nullify) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("dependent_nullify"),
        "nullify must UPDATE the child FK column to NULL"
    );
}

#[test]
fn repository_macro_dependent_helper_delete_all_bulk_deletes() {
    let generated = repository_macro(
        quote! { Post, dependent(PgVoteRepository, fk = "post_id", on_delete = delete_all) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("dependent_delete_all"),
        "delete_all must issue a bulk DELETE"
    );
}

#[test]
fn repository_macro_dependent_destroy_leaf_takes_batched_fast_path() {
    // Ledger: a plain leaf child (no hooks, not soft-delete, no
    // dependent(...) of its own) routes the Destroy arm through the same
    // dependent_delete_all() helper on_delete = delete_all already uses,
    // guarded by a runtime check that the model has no *model-attribute*
    // (#[has_many(dependent = ...)]) grandchildren either. This checks
    // Comment's OWN generated `__autumn_apply_dependent_on_conn` (used
    // when something ELSE destroys Comment as its child), so Comment must
    // declare no `dependent(...)` of its own here -- a repository that
    // itself has `dependent(...)` is the "has grandchildren" case tested
    // separately below and must NOT take this fast path.
    let generated = repository_macro(
        quote! { Comment },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains("dependent_delete_all"),
        "a hookless, non-soft-delete, dependent-free leaf must take the \
         batched dependent_delete_all fast path: {destroy_arm}"
    );
    assert!(
        destroy_arm.contains("dependents") && destroy_arm.contains("is_empty"),
        "the fast path must still guard on the model's own runtime \
         dependents() being empty: {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_destroy_with_own_dependents_skips_fast_path() {
    // A child that itself declares dependent(...) (repo-attribute
    // grandchildren) must keep the per-row loop -- dependent_delete_all()
    // has no way to recurse into a grandchild cascade.
    let generated = repository_macro(
        quote! { Comment, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        !destroy_arm.contains("dependent_delete_all"),
        "a child with its own repository-attribute dependent(...) \
         grandchildren must never take the batched fast path: {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_destroy_with_hooks_skips_fast_path() {
    // A child with hooks must keep the exact per-row loop -- the fast
    // path's dependent_delete_all() call never fires before_delete.
    let generated = repository_macro(
        quote! { Comment, hooks = CommentHooks, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        !destroy_arm.contains("dependent_delete_all"),
        "a child with before_delete hooks must never take the batched \
         fast path (it would skip the hook): {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_destroy_soft_delete_skips_fast_path() {
    // A soft-delete child must keep the per-row loop too --
    // dependent_delete_all() only ever hard-deletes.
    let generated = repository_macro(
        quote! { Comment, soft_delete, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        !destroy_arm.contains("dependent_delete_all"),
        "a soft-delete child must never take the hard-delete-only batched \
         fast path: {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_destroy_soft_delete_leaf_writes_in_chunks() {
    // The same leaf with `soft_delete`: one write for each chunk of ids, behind
    // the runtime check for model-side dependents. The per-row passes stay for a
    // model that has them.
    let generated = repository_macro(
        quote! { Comment, soft_delete },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    let batch = destroy_arm
        .find("counter_cache_before_delete_many")
        .expect("a soft-delete leaf must take the batched path");
    let guard = destroy_arm.find("is_empty").expect("runtime guard");
    let per_row = destroy_arm
        .find("counter_cache_before_delete_by_id")
        .expect("the per-row passes must stay for runtime dependents");
    assert!(guard < batch && batch < per_row, "{destroy_arm}");
    assert!(!destroy_arm.contains("dependent_delete_all"));
}

#[test]
fn repository_macro_dependent_destroy_soft_delete_with_row_work_stays_per_row() {
    // A hook, version history, a ledger or a broadcast needs each record.
    for attr in [
        quote! { Comment, soft_delete, hooks = CommentHooks },
        quote! { Comment, soft_delete, versioned = true },
        quote! { Comment, soft_delete, ledgered },
        quote! { Comment, soft_delete, broadcasts = true },
        quote! { Comment, soft_delete, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
    ] {
        let label = attr.to_string();
        let generated =
            repository_macro(attr, quote! { pub trait CommentRepository {} }).to_string();
        assert!(!generated.contains("compile_error"), "{label}");
        assert!(
            !dependent_destroy_arm(&generated).contains("counter_cache_before_delete_many"),
            "`{label}` must keep the per-row cascade"
        );
    }
}

#[cfg(feature = "position")]
#[test]
fn repository_macro_position_accepts_a_repository_attribute_dependent() {
    // #2427: `position(...)` once rejected `dependent(...)` as "untested".
    // A move never deletes a row, so the two do not interact.
    let generated = repository_macro(
        quote! { Card, position, dependent(PgNoteRepository, fk = "card_id", on_delete = destroy) },
        quote! { pub trait CardRepository {} },
    )
    .to_string();
    assert!(
        !generated.contains("compile_error"),
        "position(...) plus dependent(...) must expand: {generated}"
    );
    assert!(generated.contains("PgNoteRepository"));
}

/// The expansion of `move_to` for the repository `attr` declares.
#[cfg(feature = "position")]
fn position_move_to_body(attr: proc_macro2::TokenStream) -> String {
    let config = parse_repo_args(attr).unwrap();
    let methods =
        super::position::position_impl_methods(&config, &format_ident!("cards")).to_string();
    let start = methods.find("fn move_to").expect("move_to is generated");
    let end = methods.find("fn move_up").expect("move_up is generated");
    methods[start..end].to_owned()
}

#[cfg(feature = "position")]
#[test]
fn position_move_filters_every_statement_by_scope_and_live_rows() {
    let body = position_move_to_body(quote! {
        Card, soft_delete, position(column = "rank", scope = "board_id")
    });
    // The read of the moved row, the two forms of the row lock, the count of
    // the locked range and the UPDATE.
    let scope = quote! { .filter(cards::board_id.eq(__autumn_scope)) }.to_string();
    let live = quote! { .filter(cards::deleted_at.is_null()) }.to_string();
    assert_eq!(body.matches(&scope).count(), 5, "{body}");
    assert!(body.matches(&live).count() >= 5, "{body}");
    // The length of the list counts the same rows, through the alias.
    let length = quote! {
        __autumn_list
            .filter(__autumn_list.field(cards::board_id).eq(__autumn_scope))
            .filter(__autumn_list.field(cards::deleted_at).is_null())
            .select(::autumn_web::reexports::diesel::dsl::count_star())
    }
    .to_string();
    assert!(body.contains(&length), "{body}");
}

#[cfg(feature = "position")]
#[test]
fn position_move_locks_only_the_moved_range_and_updates_once() {
    let body = position_move_to_body(quote! { Card, position });
    let range = quote! {
        cards::table
            .filter(cards::position.ge(__autumn_first))
            .filter(cards::position.le(__autumn_last))
            .select(cards::id)
            .order(cards::id.asc())
    };
    for lock in [
        quote! { ::autumn_web::maybe_for_update!(#range) },
        quote! { ::autumn_web::__maybe_for_update_skip_locked!(#range) },
    ] {
        assert!(body.contains(&lock.to_string()), "{body}");
    }
    assert_eq!(body.matches("diesel :: update (").count(), 1, "{body}");
    assert!(!body.contains("__autumn_scope"), "{body}");
    assert!(!body.contains("deleted_at"), "{body}");
}

#[cfg(feature = "position")]
#[test]
fn repository_macro_dependent_destroy_positioned_skips_fast_path() {
    // Codex review, PR #2647: a `position(...)` child must keep the
    // per-row loop even though it has none of the other disqualifiers --
    // dependent_delete_all()'s bulk multi-row DELETE removes several
    // same-scope siblings in one statement, but the row-level compaction
    // triggers position(...) installs only ever see one departing row at
    // a time (see the `delete_chunk_size` guard in `hooked_bulk.rs`, which forces
    // single-row chunks for the identical reason), so a batched delete
    // here would leave the survivors' ranks gapped or duplicated.
    // This checks the unconditionally-generated Destroy arm on a bare
    // `position` leaf, with no grandchildren.
    let generated = repository_macro(
        quote! { Comment, position },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        !destroy_arm.contains("dependent_delete_all"),
        "a position(...) child must never take the batched fast path \
         (it would corrupt the ordering): {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_destroy_helper_is_soft_delete_aware() {
    // AC3: a soft_delete child soft-deletes its rows on cascade. The
    // child-selection live filter is gated on the parent's delete kind
    // (`__parent_soft`): kept for a soft parent, dropped for a hard parent so
    // even a pre-soft-deleted child is hard-deleted (no surviving FK row).
    let generated = repository_macro(
        quote! { Comment, soft_delete, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains("deleted_at"),
        "soft_delete repo's destroy path must soft-delete (touch deleted_at): {destroy_arm}"
    );
    assert!(
        destroy_arm.contains("if __parent_soft"),
        "the child-selection live filter must be gated on __parent_soft: {destroy_arm}"
    );
    assert!(
        destroy_arm.contains("IS NULL"),
        "the soft-parent branch must select only live children: {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_live_filter_is_parent_soft_gated_not_child_only() {
    // The live filter (`deleted_at IS NULL`) must be a RUNTIME choice keyed on
    // `__parent_soft`, not baked in unconditionally for a soft_delete child.
    // Both the destroy child-selection and the restrict EXISTS probe carry the
    // gated form `if __parent_soft { \" AND ..deleted_at.. IS NULL\" } else { \"\" }`,
    // so a hard parent delete operates on ALL physically-present children.
    let generated = repository_macro(
        quote! {
            Comment, soft_delete,
            dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy),
            dependent(PgFlagRepository, fk = "comment_id", on_delete = restrict)
        },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    let restrict_arm = dependent_restrict_arm(&generated);
    // Gated form present in both arms.
    assert!(
        destroy_arm.contains("if __parent_soft") && destroy_arm.contains("else { \"\" }"),
        "destroy live filter must be parent-soft-gated with an empty else: {destroy_arm}"
    );
    assert!(
        restrict_arm.contains("if __parent_soft") && restrict_arm.contains("else { \"\" }"),
        "restrict live filter must be parent-soft-gated with an empty else: {restrict_arm}"
    );
    // Sanity: a non-soft-delete child carries no live filter at all.
    let non_soft = repository_macro(
        quote! { Post, dependent(PgAwardRepository, fk = "post_id", on_delete = restrict) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        !non_soft.contains("deleted_at"),
        "a non-soft-delete child must have no live filter"
    );
}

#[test]
fn repository_macro_dependent_destroy_follows_parent_delete_kind() {
    // #1369 P1: a soft_delete child's destroy branch must branch on
    // `__parent_soft` — soft-deleting only when the parent is soft-deleted,
    // and hard-deleting (a real `diesel::delete`) when the parent is
    // hard-deleted, so a soft child never dangles off a hard-deleted parent.
    let generated = repository_macro(
        quote! { Comment, soft_delete, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let start = generated
        .find("__autumn_apply_dependent_on_conn")
        .expect("helper present");
    let helper = &generated[start..];
    // The helper takes the parent delete-kind flag and branches on it.
    assert!(
        helper.contains("__parent_soft"),
        "destroy must thread the parent's delete kind (__parent_soft): {helper}"
    );
    assert!(
        helper.contains("if __parent_soft"),
        "soft_delete child destroy must branch on __parent_soft: {helper}"
    );
    // Both a soft mutation (UPDATE deleted_at) and a hard delete must be
    // present in the destroy branch (one per parent-delete-kind arm).
    let destroy_at = helper
        .find("DependentAction :: Destroy")
        .expect("destroy arm present");
    let destroy_arm = &helper[destroy_at..];
    assert!(
        destroy_arm.contains("diesel :: update") && destroy_arm.contains("deleted_at"),
        "destroy soft arm must UPDATE deleted_at: {destroy_arm}"
    );
    assert!(
        destroy_arm.contains("diesel :: delete"),
        "destroy hard arm (parent hard-deleted) must issue a real DELETE even for a soft_delete child: {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_destroy_reload_does_not_filter_deleted_at() {
    // #1369 (second live-filter site): the per-id reload fetching each selected
    // child must not re-apply `deleted_at IS NULL`. The id selection is already
    // parent-soft-gated, so on a hard parent delete it returns already-soft-deleted
    // children too; a live-only reload would return `None`, skip the hard delete,
    // and leave the FK to fail the parent DELETE. Assert the reload loads the
    // selected id straight into the `maybe_for_update!` lock seam — `FOR UPDATE`
    // on Postgres, a plain read on SQLite — with no intervening `deleted_at`
    // filter, even for a soft_delete child.
    let generated = repository_macro(
        quote! { Comment, soft_delete, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains(
            "maybe_for_update ! (comments :: table . find (__cid) . select (Comment :: as_select ()))"
        ),
        "the per-ID reload must load the selected id straight into the \
         maybe_for_update! lock wrapper, with no deleted_at filter that could \
         drop a pre-soft-deleted child: {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_cascade_passes_parent_soft_flag() {
    // The soft-delete parent passes `true`; a hard-delete parent passes
    // `false`, so the child cascade can follow the parent's delete kind.
    let soft_parent = repository_macro(
        quote! { Post, soft_delete, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let soft_section = delete_by_id_section(&soft_parent);
    assert!(
        soft_section.contains("__autumn_apply_dependent_on_conn")
            && soft_section.contains(", true ,"),
        "a soft-delete parent must pass __parent_soft = true to the cascade: {soft_section}"
    );
    let hard_parent = repository_macro(
        quote! { Post, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let hard_section = delete_by_id_section(&hard_parent);
    assert!(
        hard_section.contains("__autumn_apply_dependent_on_conn")
            && hard_section.contains(", false ,"),
        "a hard-delete parent must pass __parent_soft = false to the cascade: {hard_section}"
    );
}

#[test]
fn repository_macro_helper_destroy_arm_runtime_dispatches_grandchildren_without_repo_attr_deps() {
    // Codex P1: a repository with NO repository-attribute `dependent(...)`
    // must, in its `__autumn_apply_dependent_on_conn` Destroy arm, consult
    // the child model's runtime `dependents()` and recurse into each
    // grandchild spec — so a FULLY model-declared `Post -> Comment -> Reply`
    // graph cascades all the way down. Without this the arm would delete the
    // child while its own children still FK-reference it (FK failure /
    // orphans), because `config.dependents` is empty and the #1739
    // compile-time recursion is a no-op.
    let generated = repository_macro(
        quote! { Comment },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    // The `AutumnDependents` fallback is `use`d in the helper prelude (above
    // the match); the runtime walk itself lives in the Destroy arm.
    let helper = dependent_helper_body(&generated);
    assert!(
        helper.contains("AutumnDependents"),
        "the helper must bring the AutumnDependents fallback into scope: {helper}"
    );
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains("dependents ()"),
        "no-repo-attr destroy arm must runtime-dispatch grandchildren via Model::dependents(): {destroy_arm}"
    );
    assert!(
        destroy_arm.contains(". cascade"),
        "the runtime grandchild walk must invoke each spec's cascade thunk: {destroy_arm}"
    );
}

#[test]
fn repository_macro_destroy_arm_probes_grandchild_restrict_before_child_hook() {
    // Codex round-5-A: in the shared Destroy arm, a child's own `restrict`
    // grandchild must be probed (read-only 409) BEFORE the child's
    // `before_delete` hook fires, and its mutating (`destroy`) grandchildren
    // AFTER it. Otherwise deleting a `Post -> Comment(destroy) -> Reply(restrict)`
    // graph fires `Comment::before_delete` and only then returns the restrict
    // 409 — leaving a non-transactional hook side effect on a doomed tx.
    // Order in the arm must be: grandchild-restrict probe < child before_delete
    // < grandchild-mutating cascade < child row delete.
    let generated = repository_macro(
        quote! {
            Comment,
            hooks = CommentHooks,
            dependent(PgReplyRepository, fk = "comment_id", on_delete = restrict),
            dependent(PgLikeRepository, fk = "comment_id", on_delete = destroy)
        },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    let restrict_probe_pos = destroy_arm
        .find("PgReplyRepository")
        .expect("grandchild restrict probe (Reply) must be emitted");
    let before_delete_pos = destroy_arm
        .find("before_delete")
        .expect("child before_delete hook must be emitted");
    let mutating_pos = destroy_arm
        .find("PgLikeRepository")
        .expect("grandchild mutating cascade (Like) must be emitted");
    let child_delete_pos = destroy_arm
        .find("diesel :: delete")
        .expect("child row DELETE must be emitted");
    assert!(
        restrict_probe_pos < before_delete_pos,
        "round-5-A: the grandchild restrict probe must run BEFORE the child \
         before_delete hook: {destroy_arm}"
    );
    assert!(
        before_delete_pos < mutating_pos,
        "round-5-A: mutating grandchildren must be cascaded AFTER the child \
         before_delete hook: {destroy_arm}"
    );
    assert!(
        mutating_pos < child_delete_pos,
        "round-5-A: mutating grandchildren must still be removed BEFORE the child \
         row delete (deepest-first, no FK dangle): {destroy_arm}"
    );
}

#[test]
fn repository_macro_destroy_arm_pre_scans_sibling_restricts_before_any_hook() {
    // #1800 case 2: the grandchild restrict probe must be hoisted into a
    // PRE-SCAN pass over EVERY selected child id, ahead of the per-child
    // mutating loop that fires `before_delete`. So with multiple destroy
    // siblings a later sibling's restrict grandchild aborts before an earlier
    // sibling's hook runs. Structurally: a `for __row in & __ids` pre-scan loop
    // emits the grandchild restrict probe, then a separate `for __row in __ids`
    // loop fires the child before_delete — with the probe strictly before the
    // hook (and no probe left inside the mutating loop).
    let generated = repository_macro(
        quote! {
            Comment,
            hooks = CommentHooks,
            dependent(PgReplyRepository, fk = "comment_id", on_delete = restrict),
            dependent(PgLikeRepository, fk = "comment_id", on_delete = destroy)
        },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    let prescan_pos = destroy_arm
        .find("for __row in & __ids")
        .expect("#1800 case 2: a `for __row in &__ids` restrict pre-scan pass must be emitted");
    let mutating_loop_pos = destroy_arm
        .find("for __row in __ids")
        .expect("the per-child mutating loop must still be emitted");
    let restrict_probe_pos = destroy_arm
        .find("PgReplyRepository")
        .expect("grandchild restrict probe (Reply) must be emitted");
    let before_delete_pos = destroy_arm
        .find("before_delete")
        .expect("child before_delete hook must be emitted");
    assert!(
        prescan_pos < mutating_loop_pos,
        "#1800 case 2: the restrict pre-scan loop must precede the mutating loop: {destroy_arm}"
    );
    assert!(
        prescan_pos < restrict_probe_pos && restrict_probe_pos < mutating_loop_pos,
        "#1800 case 2: the grandchild restrict probe must live in the pre-scan loop \
         (before the mutating loop), not inside the per-child mutating loop: {destroy_arm}"
    );
    assert!(
        restrict_probe_pos < before_delete_pos,
        "#1800 case 2: every sibling's restrict grandchild is probed before any \
         child before_delete hook fires: {destroy_arm}"
    );
}

#[test]
fn repository_macro_destroy_arm_locks_child_ids_before_restrict_prescan() {
    // Codex P2, "lock children before the restrict pre-scan": the child-id
    // selection feeding the sibling restrict pre-scan must take `FOR UPDATE` on
    // the selected child rows. Otherwise, under READ COMMITTED, a concurrent FK
    // insert of a `restrict` grandchild can commit after this EXISTS pass and
    // before the Phase-2 `for_update` child reload, so the child `before_delete`
    // hook still fires and the hard delete falls through to a raw FK error — or a
    // soft delete proceeds despite a live restrict dependent. Holding `FOR UPDATE`
    // on the child row blocks the concurrent insert's `FOR KEY SHARE` on that
    // referenced row, closing the TOCTOU window between probe and hook or delete.
    //
    // The child-id SELECT appends a backend-gated lock suffix rather than a
    // hard-coded `FOR UPDATE`: `... ORDER BY id{}`, where `__for_update` binds
    // `" FOR UPDATE"` on Postgres and `""` on SQLite, which rejects `SELECT …
    // FOR UPDATE`, selected in autumn-web's compilation via `backend_select!`.
    // The Postgres SQL is byte-identical to before. Structurally, the lock must
    // still apply to the `SELECT id ... ORDER BY id` query, which must precede
    // the `for __row in & __ids` pre-scan loop.
    let generated = repository_macro(
        quote! {
            Comment,
            hooks = CommentHooks,
            dependent(PgReplyRepository, fk = "comment_id", on_delete = restrict),
            dependent(PgLikeRepository, fk = "comment_id", on_delete = destroy)
        },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    // The Postgres arm of the backend-gated lock suffix must still emit
    // `FOR UPDATE`, bound into the child-id SELECT's `ORDER BY id{}` clause.
    let pg_lock_pos = destroy_arm
        .find("backend_select ! { pg => { \" FOR UPDATE\" } , sqlite => { \"\" } , }")
        .expect(
            "Codex P2: the child-id selection feeding the restrict pre-scan must \
             acquire FOR UPDATE on Postgres via the backend_select! lock seam",
        );
    let ordered_lock_pos = destroy_arm.find("ORDER BY id{}").expect(
        "Codex P2: the child-id SELECT must append the backend-gated lock \
         suffix to its ORDER BY id clause (SELECT id ... ORDER BY id{})",
    );
    let id_select_pos = destroy_arm
        .find("SELECT id FROM")
        .expect("the child-id selection query must be emitted");
    let prescan_pos = destroy_arm
        .find("for __row in & __ids")
        .expect("the restrict pre-scan loop must be emitted");
    // The backend-gated FOR UPDATE lock belongs to the child-id SELECT: the
    // `__for_update` suffix binding is emitted just before the `format!`, and
    // the `ORDER BY id{}` clause consumes it in the same query.
    assert!(
        pg_lock_pos < id_select_pos && id_select_pos < ordered_lock_pos,
        "Codex P2: the backend-gated FOR UPDATE lock must belong to the child-id \
         SELECT (ORDER BY id{{}} suffix): {destroy_arm}"
    );
    assert!(
        id_select_pos < prescan_pos && ordered_lock_pos < prescan_pos,
        "Codex P2: the locked child-id SELECT must run BEFORE the restrict \
         pre-scan EXISTS pass so no FK insert can slip between probe and hook: \
         {destroy_arm}"
    );
}

#[test]
fn repository_macro_destroy_arm_separates_all_handled_from_physical_dedup() {
    // #1800 case 1: the two dedup concerns are tracked in SEPARATE sets.
    //   * `__deleted` records EVERY handled row (soft OR physical) — it backs the
    //     bulk `delete_many` root dedup / hook double-fire guard, so a
    //     soft-deleted descendant that is also a batch root is skipped by the
    //     root hook loop (fires its `before_delete` exactly once).
    //   * `__physical` records ONLY physically-removed rows — it backs the diamond
    //     traversal revisit-skip, so a hard-delete path can still physically
    //     remove a row a soft-delete path merely marked `deleted_at` on.
    // For a `#[soft_delete]` child the `__deleted` mark is UNCONDITIONAL while the
    // `__physical` mark is gated on a physical delete (`if ! __parent_soft`).
    let soft = repository_macro(
        quote! { Comment, soft_delete, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let soft_arm = dependent_destroy_arm(&soft);
    // "All handled" mark is unconditional (NOT gated on `if ! __parent_soft`), so
    // a soft-deleted row is recorded for the bulk-root dedup.
    assert!(
        soft_arm.contains("__deleted . insert")
            && !soft_arm.contains("if ! __parent_soft { __deleted . insert"),
        "#1800 case 1: a soft_delete child must record __deleted (all handled) \
         UNCONDITIONALLY so the bulk-root dedup skips it: {soft_arm}"
    );
    // Physical mark is gated on a physical delete only.
    assert!(
        soft_arm.contains("if ! __parent_soft { __physical . insert"),
        "#1800 case 1: a soft_delete child must record __physical only on a physical \
         delete (`if ! __parent_soft`): {soft_arm}"
    );
    // The diamond revisit-skip consults the PHYSICAL set, not the all-handled set,
    // so a soft-visited row is still reachable by a later hard path.
    assert!(
        soft_arm.contains("if __physical . contains"),
        "#1800 case 1: the diamond revisit-skip must consult __physical: {soft_arm}"
    );
    assert!(
        soft_arm.contains("if __parent_soft && __record . deleted_at . is_some")
            && soft_arm.contains("continue"),
        "#1800 case 1: a redundant soft re-visit of an already-soft-deleted row \
         must be skipped: {soft_arm}"
    );
    // A non-soft child is always physically deleted, so BOTH marks are
    // unconditional (no `if ! __parent_soft` gate on either) and there is no
    // soft-revisit skip.
    let hard = repository_macro(
        quote! { Comment, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let hard_arm = dependent_destroy_arm(&hard);
    assert!(
        hard_arm.contains("__deleted . insert")
            && hard_arm.contains("__physical . insert")
            && !hard_arm.contains("if ! __parent_soft { __deleted . insert")
            && !hard_arm.contains("if ! __parent_soft { __physical . insert"),
        "#1800 case 1: a non-soft child must record BOTH __deleted and __physical \
         unconditionally: {hard_arm}"
    );
}

#[test]
fn repository_macro_bulk_root_skip_uses_all_handled_not_physical_set() {
    // #1800 case 1: the bulk `delete_many` root dedup guard — the Phase-2 root
    // skip — must consult the "all handled"
    // `__autumn_deleted` set (which records soft AND physical deletes), NOT the
    // physical-only set. Otherwise a soft-deleted descendant that is also a batch
    // root would not be skipped and its `before_delete` would fire twice. The
    // per-row diamond revisit-skip inside the leaf executor, by contrast, consults
    // the physical set.
    let generated = repository_macro(
        quote! { Node, soft_delete, hooks = NodeHooks, dependent(PgNodeRepository, fk = "parent_id", on_delete = destroy) },
        quote! { pub trait NodeRepository {} },
    )
    .to_string();
    let section = delete_many_section(&generated);
    // The bulk-root dedup (Phase 2 + hooked root loop) references the all-handled
    // set keyed by (table, id).
    assert!(
        section.contains("__autumn_deleted . contains (& (\"nodes\" , __autumn_pid))"),
        "#1800: the bulk Phase-2 root skip must consult the all-handled \
         __autumn_deleted set: {section}"
    );
    // The hooked root loop no longer needs a skip: it runs before the cascade,
    // so no root is deleted yet. It marks each root in `__autumn_deleted`.
    assert!(
        section.contains("__autumn_deleted . insert"),
        "#2427: the hooked bulk-root loop must mark each root it hooks: {section}"
    );
    // The physical-only set is threaded into the bulk cascade calls (so the leaf
    // executor's diamond revisit-skip has it) but is NOT what the bulk-root dedup
    // consults.
    assert!(
        section.contains("__autumn_physically_deleted"),
        "#1800: the physical-delete set must be threaded through the bulk cascade: {section}"
    );
    assert!(
        !section.contains("__autumn_physically_deleted . contains"),
        "#1800: the bulk-root dedup must NOT consult the physical-only set \
         (that would regress soft-delete graphs): {section}"
    );
    // And the leaf executor's per-row diamond revisit-skip consults `__physical`.
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains("if __physical . contains"),
        "#1800: the leaf diamond revisit-skip must consult the physical set: {destroy_arm}"
    );
}

#[test]
fn repository_macro_grandchild_restrict_prescan_skip_uses_physical_not_handled_set() {
    // #1800, "re-probe restricts on hard revisits": the grandchild `restrict`
    // pre-scan skip must consult the physical-delete set, not the all-handled
    // `__deleted` set. In a mixed soft/hard diamond, a row soft-deleted on an
    // earlier soft-parent path sits in `__deleted` but not in `__physical`. The
    // Phase-2 mutating loop keys its revisit-skip on `__physical` and still
    // hard-deletes that row on a later hard path, so the pre-scan must key on
    // `__physical` too and re-run the restrict probe. Keyed on `__deleted` the
    // probe would be skipped while the hard delete proceeds — firing the child
    // hook and falling through to a raw FK failure instead of the typed 409 when
    // the row has a soft-deleted restrict dependent.
    let generated = repository_macro(
        quote! { Comment, soft_delete, dependent(PgReplyRepository, fk = "comment_id", on_delete = restrict) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    // Isolate the read-only restrict PRE-SCAN region: it iterates the ids by
    // reference (`for __row in & __ids`) and ends where the Phase-2 mutating
    // loop iterates them by value (`for __row in __ids`).
    let prescan_start = destroy_arm
        .find("for __row in & __ids")
        .expect("#1800: restrict pre-scan loop (by-ref) present");
    let after = &destroy_arm[prescan_start..];
    let prescan_end = after
        .find("for __row in __ids")
        .expect("#1800: Phase-2 mutating loop (by-value) present");
    let prescan = &after[..prescan_end];
    // The pre-scan skip guard consults the physical set...
    assert!(
        prescan.contains("if ! __physical . contains"),
        "#1800: the grandchild restrict pre-scan skip must consult __physical: {prescan}"
    );
    // ...and NOT the "all handled" set (which would skip the probe on a hard
    // revisit of a soft-deleted row, letting the hard delete FK-fail).
    assert!(
        !prescan.contains("if ! __deleted . contains"),
        "#1800: the grandchild restrict pre-scan skip must NOT consult the \
         all-handled __deleted set (regresses the mixed soft/hard diamond): {prescan}"
    );
    // Consistency: the Phase-2 diamond revisit-skip below already keys on
    // `__physical`, so the pre-scan now matches it.
    assert!(
        destroy_arm.contains("if __physical . contains"),
        "#1800: the Phase-2 diamond revisit-skip must consult __physical: {destroy_arm}"
    );
}

#[test]
fn repository_macro_destroy_legs_are_probed_before_the_parent_hook() {
    // #2427: every `destroy` leg is walked read-only (`Probe`) in the up-front
    // pass, before the parent `before_delete` hook and before any mutating leg.
    // Covers the repository-attribute and the model-declared branch.
    let repo_attr = repository_macro(
        quote! { Post, hooks = PostHooks, dependent(PgCommentRepository, fk = "post_id", on_delete = destroy) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_by_id_section(&repo_attr);
    let probe_pos = section
        .find("DependentAction :: Probe")
        .expect("the destroy leg must be probed");
    let hook_pos = section
        .find("self . hooks . before_delete")
        .expect("the parent hook must be emitted");
    let destroy_pos = section
        .find("DependentAction :: Destroy")
        .expect("the destroy leg must cascade");
    assert!(
        probe_pos < hook_pos && hook_pos < destroy_pos,
        "#2427 (repo-attribute): probe, then parent hook, then cascade: {section}"
    );

    let model_side = repository_macro(
        quote! { Post, hooks = PostHooks },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_by_id_section(&model_side);
    let runtime = &section[section
        .find("__autumn_path . insert")
        .expect("runtime cascade arm present")..];
    let probe_pos = runtime
        .find("filter_map (| __s | __s . probe)")
        .expect("the runtime cascade must probe each leg");
    let hook_pos = runtime
        .find("self . hooks . before_delete")
        .expect("the parent hook must be emitted");
    assert!(
        probe_pos < hook_pos,
        "#2427 (model-declared): probe must precede the parent hook: {runtime}"
    );
}

#[test]
fn repository_macro_probe_arm_is_read_only_and_cycle_safe() {
    // #2427: the `Probe` arm locks the child ids like the Destroy arm, probes
    // restricts, recurses into destroy legs, and writes nothing. It guards
    // cycles with a push/pop on `__path`.
    let generated = repository_macro(
        quote! { Comment, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy), dependent(PgGuardRepository, fk = "comment_id", on_delete = restrict) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let helper = dependent_helper_body(&generated);
    let start = helper
        .find("DependentAction :: Probe =>")
        .expect("probe arm present");
    let arm = &helper[start..];
    let arm = &arm[..arm
        .find("DependentAction :: Destroy =>")
        .unwrap_or(arm.len())];
    assert!(
        arm.contains("FOR UPDATE"),
        "probe must lock child ids: {arm}"
    );
    assert!(
        arm.contains("DependentAction :: Probe") && arm.contains("DependentAction :: Restrict"),
        "probe must recurse into destroy legs and probe restrict legs: {arm}"
    );
    assert!(
        arm.contains("__path . insert") && arm.contains("__path . remove"),
        "probe must push and pop the active path: {arm}"
    );
    assert!(
        arm.contains("#probed"),
        "probe must record probed rows, or a diamond costs 2^depth reads: {arm}"
    );
    for write in [
        "diesel :: delete",
        "diesel :: update",
        "before_delete",
        "__physical . insert",
    ] {
        assert!(
            !arm.contains(write),
            "probe must not write ({write}): {arm}"
        );
    }
}

#[test]
fn repository_macro_probe_skips_a_leg_with_nothing_below_it() {
    // #2427: a leaf with no restrict or destroy leg has nothing to probe, so
    // its probe arm must not read or lock the child rows.
    let generated = repository_macro(
        quote! { Comment, dependent(PgReplyRepository, fk = "comment_id", on_delete = delete_all) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let helper = dependent_helper_body(&generated);
    let start = helper
        .find("DependentAction :: Probe =>")
        .expect("probe arm present");
    let arm = &helper[start..];
    let arm = &arm[..arm
        .find("DependentAction :: Destroy =>")
        .unwrap_or(arm.len())];
    assert!(
        !arm.contains("FOR UPDATE"),
        "no select for an empty probe: {arm}"
    );
}

#[test]
fn repository_macro_parent_restrict_probed_before_parent_before_delete_hook() {
    // #1800 case 3: `assemble_cascade_body` must emit the parent's `restrict`
    // dependent probe BEFORE the parent `before_delete` hook, mirroring the
    // child-tier ordering — a restrict 409 must not leave a non-transactional
    // parent hook side effect behind. Covers BOTH the repository-attribute
    // (compile-time) and the model-declared (runtime) cascade branches.
    //
    // Repository-attribute branch: a hooked parent with a restrict dependent.
    let repo_attr = repository_macro(
        quote! { Post, hooks = PostHooks, dependent(PgGuardRepository, fk = "post_id", on_delete = restrict) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_by_id_section(&repo_attr);
    let restrict_pos = section
        .find("DependentAction :: Restrict")
        .expect("the parent restrict cascade call must be emitted");
    let hook_pos = section
        .find("self . hooks . before_delete")
        .expect("the parent before_delete hook must be emitted");
    assert!(
        restrict_pos < hook_pos,
        "#1800 case 3 (repo-attribute): the parent restrict probe must precede the \
         parent before_delete hook: {section}"
    );

    // Model-declared branch: no repository-attribute dependent(...), so the
    // parent cascade dispatches at runtime via Model::dependents(). The
    // generated body has two arms (`if __autumn_rt_deps.is_empty()` plain path,
    // `else` runtime-cascade path); scope to the runtime arm (it seeds
    // `__autumn_path`) so the plain arm's hook doesn't confuse the ordering. The
    // Phase-1 restrict loop (filtering on DependentAction::Restrict) must precede
    // the parent before_delete hook there.
    let model_side = repository_macro(
        quote! { Post, hooks = PostHooks },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let section = delete_by_id_section(&model_side);
    let runtime_arm_pos = section
        .find("__autumn_path . insert")
        .expect("the runtime cascade arm (seeding __autumn_path) must be emitted");
    let runtime_arm = &section[runtime_arm_pos..];
    let restrict_pos = runtime_arm
        .find("== :: autumn_web :: repository :: DependentAction :: Restrict")
        .expect("the runtime Phase-1 restrict filter must be emitted");
    let hook_pos = runtime_arm
        .find("self . hooks . before_delete")
        .expect("the parent before_delete hook must be emitted");
    assert!(
        restrict_pos < hook_pos,
        "#1800 case 3 (model-declared): the runtime restrict probe loop must precede \
         the parent before_delete hook: {runtime_arm}"
    );
}

#[test]
fn repository_macro_helper_destroy_arm_repo_attr_deps_do_not_runtime_dispatch() {
    // Precedence (Codex P1, mirrors the top-level rule exactly to avoid
    // double-cascade): a repository-attribute `dependent(...)` WINS — the
    // Destroy arm keeps the #1739 compile-time grandchild recursion ONLY and
    // must NOT also walk the runtime `Model::dependents()`, so a grandchild
    // is never processed by both paths.
    let generated = repository_macro(
        quote! { Comment, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let helper = dependent_helper_body(&generated);
    assert!(
        !helper.contains("AutumnDependents"),
        "a repo-attribute dependent(...) helper must not runtime-dispatch \
         (repo-attr wins, no double-cascade): {helper}"
    );
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains("__autumn_apply_dependent_on_conn"),
        "the #1739 compile-time grandchild recursion must remain: {destroy_arm}"
    );
}

#[test]
fn repository_macro_dependent_destroy_helper_fires_child_hooks() {
    // AC4: destroy fires the child's before_delete lifecycle hook.
    let generated = repository_macro(
        quote! { Comment, hooks = CommentHooks, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let start = generated
        .find("__autumn_apply_dependent_on_conn")
        .expect("helper present");
    let helper = &generated[start..];
    assert!(
        helper.contains("before_delete"),
        "destroy path must fire the child's before_delete hook: {helper}"
    );
}

#[test]
fn repository_macro_dependent_destroy_defers_broadcast_to_post_commit() {
    // AC4 + broadcast timing: a `broadcasts = true` (non-commit-hook) child
    // must NOT publish mid-transaction — a rollback couldn't retract it.
    // Instead the cascade *accumulates* (topic, dom_id) into a buffer, and
    // the parent publishes them only AFTER the tx closure commits.
    let generated = repository_macro(
        quote! { Comment, broadcasts = true, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    // Child side: the destroy arm ACCUMULATES, it does not publish mid-tx.
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains("__ret_broadcasts . push"),
        "broadcasts-only child destroy must accumulate (topic, dom_id), not publish: {destroy_arm}"
    );
    assert!(
        !destroy_arm.contains("publish_oob"),
        "the child cascade must not publish an OOB broadcast mid-transaction: {destroy_arm}"
    );
    assert!(
        !destroy_arm.contains("enqueue_repository_commit_hook_on_conn"),
        "a broadcasts-only child must not enqueue a durable commit hook: {destroy_arm}"
    );
    // Parent side: the deferred broadcasts are published AFTER the tx closure
    // (post-commit), i.e. after the connection is dropped.
    let section = delete_by_id_section(&generated);
    let tx_pos = section
        .find("scoped_immediate_transaction")
        .expect("dependent delete_by_id opens an immediate write transaction (#1996)");
    let drop_pos = section
        .find("mem :: drop")
        .expect("dependent delete_by_id drops the conn after the tx");
    let publish_pos = section
        .find("publish_deferred_dependent_broadcasts")
        .expect("parent must publish deferred cascade broadcasts");
    assert!(
        tx_pos < drop_pos && drop_pos < publish_pos,
        "deferred cascade broadcasts must be published AFTER the tx closure / conn drop (post-commit): {section}"
    );
}

#[test]
fn repository_macro_dependent_destroy_commit_hooks_child_enqueues_and_does_not_broadcast() {
    // A commit_hooks child enqueues the durable hook (which carries the
    // broadcast) and must NOT also accumulate/publish inline — no double emit.
    let generated = repository_macro(
        quote! { Comment, hooks = CommentHooks, commit_hooks = true, broadcasts = true, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains("enqueue_repository_commit_hook_on_conn"),
        "a commit_hooks child destroy must enqueue the durable commit hook: {destroy_arm}"
    );
    assert!(
        !destroy_arm.contains("publish_oob") && !destroy_arm.contains("__ret_broadcasts . push"),
        "a commit_hooks child must not also accumulate/publish the inline broadcast (no double emit): {destroy_arm}"
    );
}

/// The cascade's topic and dom id expressions already yield owned
/// `String`s, so the accumulated `(topic, dom_id)` pair takes them as-is
/// instead of copying each through `ToString::to_string(&..)` per row.
#[test]
fn repository_macro_dependent_destroy_broadcast_does_not_recopy_topic_or_dom_id() {
    let generated = repository_macro(
        quote! { Comment, broadcasts = true, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    let destroy_arm = dependent_destroy_arm(&generated);
    assert!(
        destroy_arm.contains("__ret_broadcasts . push"),
        "{destroy_arm}"
    );
    assert!(
        !destroy_arm.contains("ToString :: to_string (&"),
        "the cascade must not copy an already-owned topic / dom id: {destroy_arm}"
    );
    // The pushed values themselves are unchanged: the static topic and the
    // model's own `LiveFragment::dom_id`.
    assert!(
        destroy_arm.contains(
            "let __del_topic : :: std :: string :: String = :: std :: string :: ToString :: to_string (\"comments\") ;"
        ),
        "{destroy_arm}"
    );
    assert!(
        destroy_arm.contains(
            "let __del_id : :: std :: string :: String = < Comment as :: autumn_web :: live :: LiveFragment > :: dom_id (__broadcast_rec) ;"
        ),
        "{destroy_arm}"
    );
}

/// A static broadcast topic and the create container are spliced as
/// `&'static str` literals at the publish sites that only borrow them,
/// rather than re-owned per publish — on both the inline (`--live`) path
/// and the commit-hook runner.
#[test]
fn repository_macro_broadcast_static_topic_and_container_are_borrowed() {
    for args in [
        quote! { Post, broadcasts = true },
        quote! { Post, hooks = PostHooks, commit_hooks = true, broadcasts = true },
    ] {
        let generated = repository_macro(args, quote! { pub trait PostRepository {} }).to_string();
        assert!(
            generated.contains("let __topic = \"posts\" ;"),
            "a static topic must be borrowed at the publish site: {generated}"
        );
        assert!(
            !generated
                .contains("let __topic = :: std :: string :: ToString :: to_string (\"posts\")"),
            "a static topic must not be re-owned per publish: {generated}"
        );
        assert!(
            generated.contains("let __create_id : & str = \"posts-list\" ;")
                && !generated.contains("\"posts-list\" . to_string ()"),
            "the create container must be a borrowed literal: {generated}"
        );
        assert!(
            generated.contains("publish_oob (& __topic , __create_id ,"),
            "the create publish must pass the borrowed container id: {generated}"
        );
    }
}

/// A tenant-scoped static topic goes through `scoped_topic`, which adds the
/// tenant prefix; the inner topic argument is the literal rather than a fresh
/// `String`.
#[test]
fn repository_macro_broadcast_tenant_scoped_static_topic_formats_the_literal() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, broadcasts = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains(
            ":: autumn_web :: tenancy :: scoped_topic (& __record_ref . tenant_id , \"posts\")"
        ),
        "a tenant-scoped topic is scoped to the record's tenant: {generated}"
    );
    assert!(
        !generated.contains("\"tenant:{}:{}\""),
        "the macro no longer formats the tenant prefix itself: {generated}"
    );
}

/// `generate_topic_ref` only diverges from `generate_topic_format` for a
/// topic without `{`: that one becomes its own literal. Placeholder topics
/// and an unclosed `{` keep the owned expression, byte-for-byte.
#[test]
fn generate_topic_ref_borrows_only_static_topics() {
    let record = quote! { __record_ref };
    assert_eq!(
        generate_topic_ref("posts", &record)
            .expect("static topic")
            .to_string(),
        "\"posts\""
    );
    assert_eq!(
        generate_topic_format("posts", &record)
            .expect("static topic")
            .to_string(),
        ":: std :: string :: ToString :: to_string (\"posts\")",
        "the owned form, still used by String-typed slots, is unchanged"
    );
    // A `}` alone is not a placeholder: the literal is the same bytes the
    // owned form copies.
    assert_eq!(
        generate_topic_ref("a}b", &record)
            .expect("static topic")
            .to_string(),
        "\"a}b\""
    );
    for topic in ["feed:{category}", "a{b", "{tenant}:{category}"] {
        assert_eq!(
            generate_topic_ref(topic, &record)
                .expect("valid topic")
                .to_string(),
            generate_topic_format(topic, &record)
                .expect("valid topic")
                .to_string(),
            "`{topic}` must keep the owned expression"
        );
    }
    assert!(
        generate_topic_ref("{}", &record).is_err(),
        "an empty placeholder is still rejected"
    );
}

/// A closed `{field}` becomes a format argument; an unclosed `{` stays
/// literal text with everything after it.
#[test]
fn generate_topic_format_reads_placeholders_and_keeps_an_unclosed_brace() {
    let record = quote! { r };
    let placeholder = generate_topic_format("feed:{category}:x", &record)
        .expect("valid topic")
        .to_string();
    assert!(placeholder.contains("\"feed:{}:x\""), "{placeholder}");
    assert!(placeholder.contains("r . category"), "{placeholder}");
    assert_eq!(
        generate_topic_format("a{b:c", &record)
            .expect("unclosed brace is literal")
            .to_string(),
        ":: std :: string :: ToString :: to_string (\"a{b:c\")"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_generates_typed_list_method() {
    // #1126: `list()` is generated alongside `page()` and delegates
    // ordering/filtering to the model's typed, allowlisted helpers — never
    // raw SQL built from request input.
    let generated = repository_macro(
        quote! { Post, api = "/api/posts" },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("fn list"),
        "repository must declare a `list` method: {generated}"
    );
    assert!(
        generated.contains("Post :: __autumn_list_apply_filters")
            && generated.contains("Post :: __autumn_list_apply_order"),
        "list() must apply sort/filter through the model's typed allowlist helpers: {generated}"
    );
    assert!(
        generated.contains("into_boxed"),
        "list() must build a boxed Diesel query (typed DSL), not string SQL: {generated}"
    );
    // The `list` body must not fabricate a raw ORDER BY / sql_query from the
    // request — the allowlist helpers are the only ordering path.
    let list_pos = generated.find("async fn list").expect("list impl present");
    let list_body = &generated[list_pos..(list_pos + 2500).min(generated.len())];
    assert!(
        !list_body.contains("ORDER BY") && !list_body.contains("sql_query"),
        "list() must not interpolate request-derived ORDER BY / raw SQL: {list_body}"
    );
    // #1841: without `owner =`, no scoped methods are emitted (zero impact
    // on ordinary repositories).
    assert!(
        !generated.contains("list_scoped") && !generated.contains("search_page_scoped"),
        "no `owner =` attr must emit no owner-scoped methods: {generated}"
    );
}

#[test]
fn parse_repo_args_with_owner() {
    // #1841: `owner = <column>` is parsed onto `RepoConfig::owner_column`.
    // No `api = "..."` here: paired with `api` and no `policy`/`scope`,
    // `owner` alone is now a hard compile error (Warden 2026-09-13) — see
    // `repository_owner_api_without_policy_or_scope_is_rejected` below.
    let tokens: proc_macro2::TokenStream = r"Post, owner = author_id".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(
        config.owner_column.as_deref(),
        Some("author_id"),
        "owner attribute must be stored on RepoConfig"
    );
}

#[test]
fn repository_owner_scoped_list_filters_owner_in_count_and_page() {
    // #1841: `owner =` emits `list_scoped(owner_id, ..)` whose owner filter is
    // applied to BOTH the COUNT and the page query, before the allowlisted
    // sort/filter helpers, so `total` and the returned rows can never be
    // widened past the owner's rows.
    //
    // No `api = "..."` here (Warden 2026-09-13): `list_scoped` generation
    // is gated purely on `owner_column`, not on `api`, and `api` +
    // `owner` with no `policy`/`scope` is now a compile error — see
    // `repository_owner_api_without_policy_or_scope_is_rejected` below.
    let generated = repository_macro(
        quote! { Post, owner = author_id },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("fn list_scoped"),
        "owner-scoped repository must declare `list_scoped`: {generated}"
    );
    let pos = generated
        .find("async fn list_scoped")
        .expect("list_scoped impl present");
    let body = &generated[pos..(pos + 3000).min(generated.len())];
    // The owner filter must appear twice — once on the count query and once
    // on the page query (`__count_q` / `__page_q` each gain a `.filter`).
    let owner_filters = body.matches("posts :: author_id . eq (owner_id)").count();
    assert!(
        owner_filters >= 2,
        "list_scoped must filter by owner on both the count and page query \
         (found {owner_filters}): {body}"
    );
    assert!(
        body.contains("__count_q = __count_q . filter (posts :: author_id . eq (owner_id))")
            && body.contains("__page_q = __page_q . filter (posts :: author_id . eq (owner_id))"),
        "list_scoped must filter both __count_q and __page_q by owner: {body}"
    );
}

/// Returns the body of the generated `async fn <name>` up to the next
/// `async fn`, so a check cannot read into the next method.
fn generated_method_body<'a>(generated: &'a str, name: &str) -> &'a str {
    let needle = format!("async fn {name} (");
    let start = generated
        .find(&needle)
        .unwrap_or_else(|| panic!("`{name}` impl not found: {generated}"));
    let rest = &generated[start + needle.len()..];
    let end = rest.find("async fn ").unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn repository_list_rows_is_one_count_free_statement() {
    // #2185: `list_rows` is `list` without the `COUNT(*)` and without the
    // offset. It loads up to `limit` rows in one statement.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(
        generated.contains("fn list_rows (& self , query : & :: autumn_web :: pagination :: ListQuery , limit : usize"),
        "repository must declare `list_rows(query, limit)`: {generated}"
    );
    let body = generated_method_body(&generated, "list_rows");
    assert!(
        body.contains("Post :: __autumn_list_apply_filters")
            && body.contains("Post :: __autumn_list_apply_order"),
        "list_rows must use the same allowlist helpers as list: {body}"
    );
    assert!(
        !body.contains(". count ()"),
        "list_rows must not run a COUNT(*): {body}"
    );
    assert!(
        !body.contains(". offset ("),
        "list_rows must read from the first row, with no offset: {body}"
    );
    assert!(
        body.contains(". limit (__limit)"),
        "list_rows must bound the read with the caller's limit: {body}"
    );
    assert!(
        body.contains("< i64 as :: core :: convert :: TryFrom < usize >> :: try_from (limit)"),
        "list_rows must convert the limit without a wrapping cast: {body}"
    );
    assert!(
        body.contains("__autumn_acquire_read_conn"),
        "list_rows must keep the read routing of list: {body}"
    );
    assert_eq!(
        body.matches(". load :: <").count(),
        1,
        "list_rows must issue exactly one statement: {body}"
    );
    assert!(
        !generated.contains("list_scoped_rows"),
        "no `owner =` attr must emit no owner-scoped methods: {generated}"
    );
}

#[test]
fn repository_list_rows_keeps_the_soft_delete_filter_of_list() {
    // #2185: the export must not show rows the index hides.
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let list = generated_method_body(&generated, "list");
    let rows = generated_method_body(&generated, "list_rows");
    let filter = "posts :: deleted_at . is_null ()";
    assert!(list.contains(filter), "list premise changed: {list}");
    assert!(
        rows.contains(filter),
        "list_rows must exclude soft-deleted rows like list: {rows}"
    );
}

#[test]
fn repository_list_rows_keeps_the_tenant_filter_of_list() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let rows = generated_method_body(&generated, "list_rows");
    assert!(
        rows.contains("current_tenant_string")
            && rows.contains("posts :: tenant_id . eq (t . clone ())"),
        "list_rows must scope to the current tenant like list: {rows}"
    );
}

#[test]
fn repository_list_rows_keeps_the_cross_shard_guard_of_list() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let rows = generated_method_body(&generated, "list_rows");
    assert!(
        rows.contains("cross-shard list_rows is not supported"),
        "list_rows must reject a cross-shard read like list: {rows}"
    );
}

#[test]
fn repository_list_rows_rejects_across_tenants_without_a_shard_set() {
    // A sharded repository built without shard context (e.g.
    // `with_pool_untracked`) has one pool. An across-tenant read there drops
    // the tenant filter and reads that one shard: a partial result with no
    // error. Reject it, as the derived reads do (#1741).
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded, owner = author_id },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    for method in ["list_rows", "list_scoped_rows"] {
        let body = generated_method_body(&generated, method);
        let guard = body
            .find("if self . across_tenants")
            .unwrap_or_else(|| panic!("{method} must check across_tenants: {body}"));
        let no_shards = body
            .find("if self . __autumn_shards . is_none ()")
            .unwrap_or_else(|| panic!("{method} must check for a missing shard set: {body}"));
        let read = body
            .find("__autumn_acquire_read_conn")
            .unwrap_or_else(|| panic!("{method} must read through the routed pool: {body}"));
        assert!(
            guard < no_shards && no_shards < read,
            "{method} must reject a shardless across-tenant read before it reads: {body}"
        );
        assert!(
            body.contains(&format!(
                "cross-shard {method} requires a configured shard set"
            )),
            "{method} must name the missing shard set: {body}"
        );
    }
}

#[test]
fn repository_owner_scoped_list_rows_filters_owner_before_the_allowlist() {
    // #2185: the owner-scoped export reads through `list_scoped_rows`. The
    // owner filter comes before the request filters, so `filter[..]` can
    // only narrow the owner's rows.
    let generated = repository_macro(
        quote! { Post, owner = author_id, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("fn list_scoped_rows (& self , owner_id : i64 , query : & :: autumn_web :: pagination :: ListQuery , limit : usize"),
        "owner-scoped repository must declare `list_scoped_rows`: {generated}"
    );
    let body = generated_method_body(&generated, "list_scoped_rows");
    let owner = body
        .find("posts :: author_id . eq (owner_id)")
        .unwrap_or_else(|| panic!("list_scoped_rows must filter by owner: {body}"));
    let allowlist = body
        .find("Post :: __autumn_list_apply_filters")
        .unwrap_or_else(|| panic!("list_scoped_rows must apply the allowlist: {body}"));
    assert!(
        owner < allowlist,
        "the owner filter must come before the request filters: {body}"
    );
    assert!(
        body.contains("posts :: deleted_at . is_null ()"),
        "list_scoped_rows must exclude soft-deleted rows: {body}"
    );
    assert!(
        !body.contains(". count ()") && !body.contains(". offset ("),
        "list_scoped_rows must be one count-free read: {body}"
    );
}

#[test]
fn repository_owner_scoped_search_filters_all_three_phases() {
    // #1841: `owner =` + `searchable` emits `search_page_scoped(owner_id, ..)`
    // that filters the COUNT raw SQL, the id-SELECT raw SQL, AND the typed
    // hydration query by owner — all three, or `total`/rows would disagree
    // and the endpoint could leak another user's rows.
    //
    // No `api = "..."` here (Warden 2026-09-13): `search_page_scoped`
    // generation is gated on `owner_column` + `searchable`, not on `api`,
    // and `api` + `owner` with no `policy`/`scope` is now a compile error
    // — see `repository_owner_api_without_policy_or_scope_is_rejected`.
    let generated = repository_macro(
        quote! { Post, owner = author_id, searchable },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("fn search_page_scoped"),
        "owner-scoped searchable repository must declare `search_page_scoped`: {generated}"
    );
    let pos = generated
        .find("async fn search_page_scoped")
        .expect("search_page_scoped impl present");
    // #1996: the pg/sqlite `backend_select!` fork roughly doubled this method
    // body, so widen the window from 9000 to 24000 to still reach the typed
    // hydration owner filter (the filter itself is unchanged — the pg + sqlite
    // COUNT/SELECT arms are simply emitted before it).
    let body = &generated[pos..(pos + 24000).min(generated.len())];
    // (a) COUNT raw SQL owner clause, (b) id-SELECT raw SQL owner clause —
    // both go through the `" AND author_id = $3"` literal appended to
    // count_sql / select_sql.
    assert!(
        body.contains("\" AND author_id = $3\""),
        "search_page_scoped raw SQL (count + select) must filter by owner: {body}"
    );
    // owner id is bound positionally, never string-interpolated.
    assert!(
        body.contains(". bind :: < :: autumn_web :: reexports :: diesel :: sql_types :: BigInt , _ > (owner_id)"),
        "search_page_scoped must bind owner_id as a positional BigInt param: {body}"
    );
    // (c) typed hydration owner filter.
    assert!(
        body.contains(
            "records_query = records_query . filter (posts :: author_id . eq (owner_id))"
        ),
        "search_page_scoped hydration query must filter by owner: {body}"
    );
}

// Warden 2026-09-13: `owner = <column>` never gated the generated
// `api = "..."` CRUD routes — only the opt-in `list_scoped`/
// `search_page_scoped` methods a hand-written handler must call
// explicitly. `#[repository(api = "...", owner = author_id)]` with no
// `policy`/`scope` therefore compiled to a fully public REST API (every
// row readable via `GET <api>`, any single row readable/overwritable/
// deletable by id via `GET`/`PUT`/`DELETE <api>/{id}`) despite reading,
// at the declaration site, like a per-owner-scoped one. Reject the
// combination at compile time instead of silently shipping it.
#[cfg(feature = "api")]
#[test]
fn repository_owner_api_without_policy_or_scope_is_rejected() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", owner = author_id"#.parse().unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!(
            "owner = <column> next to api = \"...\" with no policy/scope must be rejected: \
             it silently ships an unscoped CRUD API"
        );
    };
    assert!(
        err.to_string().contains("owner = <column> has no effect"),
        "unexpected error: {err}"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_owner_api_with_policy_is_accepted() {
    // Adding `policy = Type` alongside `owner` + `api` is the documented
    // way out: the auto-API's `has_policy` branch (`__check_policy_scoped`)
    // actually gates `show`/`update`/`delete`, and a `policy`-aware list
    // body gates `GET <api>` too. `owner_column` still drives
    // `list_scoped`/`search_page_scoped` for any hand-written route that
    // wants the cheaper SQL-level filter instead.
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", owner = author_id, policy = PostPolicy"#
            .parse()
            .unwrap();
    assert!(
        parse_repo_args(tokens).is_ok(),
        "owner = <column> + policy = Type alongside api = \"...\" must be accepted"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_owner_api_with_scope_but_no_policy_is_rejected() {
    // `scope = Type` alone must NOT satisfy the gate: it only filters the
    // list endpoint's SQL query (`scope_list_body`'s `scope_type.is_some()`
    // arm). `_api_get`/`_api_update`/`_api_delete` have no `scope`-driven
    // equivalent — only `has_policy` gates them
    // (`policy_check_show`/`policy_check_update_pre`/
    // `policy_check_delete_pre`) — so accepting `scope` on its own would
    // leave every single-record route fully unguarded. Caught in review
    // (Codex, PR #2770) on the first cut of this fix, which wrongly
    // accepted `scope` as an alternative to `policy`.
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", owner = author_id, scope = PostScope"#
            .parse()
            .unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!(
            "owner = <column> + scope = Type (no policy) next to api = \"...\" must be \
             rejected: scope only filters the list endpoint, leaving show/update/delete open"
        );
    };
    assert!(
        err.to_string().contains("owner = <column> has no effect"),
        "unexpected error: {err}"
    );
}

#[cfg(feature = "api")]
#[test]
fn repository_owner_api_with_policy_and_scope_is_accepted() {
    // The full, efficient combination: `policy` gates every single-record
    // route and (absent a faster `scope`) the list endpoint too;
    // `scope` on top gives the list endpoint a cheaper SQL-level filter
    // instead of the in-memory `can_show` sweep.
    let tokens: proc_macro2::TokenStream =
        r#"Post, api = "/api/posts", owner = author_id, policy = PostPolicy, scope = PostScope"#
            .parse()
            .unwrap();
    assert!(
        parse_repo_args(tokens).is_ok(),
        "owner = <column> + policy = Type + scope = Type alongside api = \"...\" must be accepted"
    );
}

#[test]
fn repository_owner_without_api_is_accepted() {
    // `owner =` with no `api =` at all is unaffected: it only emits the
    // opt-in `list_scoped`/`search_page_scoped` methods for a
    // hand-written route to call, and generates no HTTP surface of its
    // own to leave unscoped.
    let tokens: proc_macro2::TokenStream = r"Post, owner = author_id".parse().unwrap();
    assert!(
        parse_repo_args(tokens).is_ok(),
        "owner = <column> with no api = \"...\" must be accepted"
    );
}

#[test]
fn snake_case_simple() {
    assert_eq!(to_snake_case("Bookmark"), "bookmark");
}

#[test]
fn snake_case_multi_word() {
    assert_eq!(to_snake_case("PageRevision"), "page_revision");
}

#[test]
fn snake_case_already_lower() {
    assert_eq!(to_snake_case("widget"), "widget");
}

// ── Pagination method generation (issue #681) ──────────────────

#[test]
fn parse_repo_args_with_cursor_key() {
    let tokens: proc_macro2::TokenStream = "Post, cursor_key = created_at".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert_eq!(
        config.cursor_key.as_deref(),
        Some("created_at"),
        "cursor_key attribute must be stored on RepoConfig"
    );
    assert!(
        config.cursor_key_type.is_none(),
        "cursor_key_type must be None when not specified"
    );
}

#[test]
fn parse_repo_args_with_cursor_key_and_type() {
    let tokens: proc_macro2::TokenStream =
        "Post, cursor_key = created_at, cursor_key_type = autumn_web::time::civil::DateTime"
            .parse()
            .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.cursor_key.as_deref(), Some("created_at"));
    assert!(
        config.cursor_key_type.is_some(),
        "cursor_key_type must be parsed when specified"
    );
    assert_eq!(
        config.cursor_key_type.as_ref().map(|p| p
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::")),
        Some("autumn_web::time::civil::DateTime".to_string()),
    );
}

#[cfg(feature = "api")]
#[test]
fn parse_repo_args_cursor_key_combined_with_api() {
    let tokens: proc_macro2::TokenStream = r#"Post, api = "/api/posts", cursor_key = created_at"#
        .parse()
        .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.api_path.as_deref(), Some("/api/posts"));
    assert_eq!(config.cursor_key.as_deref(), Some("created_at"));
}

#[test]
fn repository_macro_generates_page_method_in_trait_and_impl() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    assert!(
        generated.contains("fn page"),
        "repository macro must generate a page() method in the trait: {generated}"
    );
    assert!(
        generated.contains("PageRequest"),
        "page() method must accept a PageRequest parameter: {generated}"
    );
    assert!(
        generated.contains("Page <"),
        "page() method must return Page<Model> in the trait: {generated}"
    );
    assert!(
        generated.contains("order"),
        "page() method must include ORDER BY for deterministic results: {generated}"
    );
}

#[test]
fn repository_macro_generates_cursor_page_when_cursor_key_set() {
    let generated = repository_macro(
        quote! { Post, cursor_key = created_at },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("fn cursor_page"),
        "cursor_key attribute must cause cursor_page() to be generated: {generated}"
    );
    assert!(
        generated.contains("CursorRequest"),
        "cursor_page() must accept a CursorRequest parameter: {generated}"
    );
    assert!(
        generated.contains("CursorPage <"),
        "cursor_page() must return CursorPage<Model>: {generated}"
    );
    // Without cursor_key_type the id-only cursor is used (always compiles).
    assert!(
        generated.contains("decode :: < i64 >") || generated.contains("decode::<i64>"),
        "cursor_page() without cursor_key_type must use id-only cursor: {generated}"
    );
}

#[test]
fn repository_macro_generates_two_part_filter_when_cursor_key_type_set() {
    let generated = repository_macro(
        quote! { Post, cursor_key = created_at, cursor_key_type = autumn_web::time::Timestamp },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("fn cursor_page"),
        "cursor_key + cursor_key_type must generate cursor_page(): {generated}"
    );
    // The two-part keyset filter is one row comparison, which an index on
    // `(cursor_key, id)` serves from the cursor.
    let filter = "query . filter (:: autumn_web :: repository :: keyset_before (\
                  posts :: created_at , posts :: id , \
                  :: autumn_web :: db :: SqlTimestamp :: from (after_k) , after_id ,))";
    assert!(
        generated.contains(filter),
        "cursor_key_type must cause a two-part keyset filter, with a `jiff` key \
         bound through its Diesel wrapper: {generated}"
    );
    // Concrete type ΓÇö no inference placeholder.
    assert!(
        generated.contains("decode :: < (autumn_web :: time :: Timestamp , i64) >"),
        "cursor_key_type must appear in the decode call: {generated}"
    );
}

#[test]
fn repository_macro_does_not_generate_cursor_page_without_cursor_key() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    assert!(
        !generated.contains("cursor_page"),
        "cursor_page() must only be generated when cursor_key is declared: {generated}"
    );
}

// ── Soft-delete generation (issue #689) ───────────────────────

#[test]
fn parse_repo_args_recognizes_soft_delete_flag() {
    let tokens: proc_macro2::TokenStream = "Post, soft_delete".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert!(
        config.soft_delete,
        "soft_delete flag must be stored on RepoConfig"
    );
}

#[test]
fn soft_delete_config_is_false_by_default() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(
        !config.soft_delete,
        "soft_delete must default to false when not specified"
    );
}

#[cfg(feature = "api")]
#[test]
fn soft_delete_combined_with_api() {
    let tokens: proc_macro2::TokenStream =
        r#"Post, soft_delete, api = "/api/posts""#.parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(config.soft_delete);
    assert_eq!(config.api_path.as_deref(), Some("/api/posts"));
}

#[test]
fn soft_delete_combined_with_hooks() {
    let tokens: proc_macro2::TokenStream = "Post, soft_delete, hooks = PostHooks".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(config.soft_delete);
    assert!(config.hooks_type.is_some());
}

#[test]
fn repository_macro_soft_delete_generates_restore_and_purge_methods() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("fn restore"),
        "soft_delete must generate a restore() method in the trait: {generated}"
    );
    assert!(
        generated.contains("fn purge"),
        "soft_delete must generate a purge() method in the trait: {generated}"
    );
}

#[test]
fn repository_macro_soft_delete_generates_with_deleted_and_only_deleted() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("fn with_deleted"),
        "soft_delete must generate a with_deleted() method: {generated}"
    );
    assert!(
        generated.contains("fn only_deleted"),
        "soft_delete must generate an only_deleted() method: {generated}"
    );
}

#[test]
fn repository_macro_soft_delete_delete_uses_update_not_hard_delete() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // The delete_by_id body must issue UPDATE, not DELETE FROM
    assert!(
        generated.contains("deleted_at"),
        "soft_delete delete_by_id must reference deleted_at column: {generated}"
    );
    // Must not issue a hard DELETE in delete_by_id (purge is separate)
    // The only DELETE FROM is in purge().
    let delete_count = generated.matches("diesel :: delete").count();
    let purge_count = generated.matches("fn purge").count();
    assert!(
        delete_count <= purge_count + 1,
        "soft_delete delete_by_id must not issue a hard DELETE; only purge() should: {generated}"
    );
}

#[test]
fn repository_macro_soft_delete_find_all_filters_deleted_at_is_null() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("deleted_at") && generated.contains("is_null"),
        "soft_delete find_all must filter rows where deleted_at IS NULL: {generated}"
    );
}

#[test]
fn repository_macro_without_soft_delete_does_not_generate_restore_or_purge() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    assert!(
        !generated.contains("fn restore"),
        "non-soft-delete repository must not generate restore(): {generated}"
    );
    assert!(
        !generated.contains("fn purge"),
        "non-soft-delete repository must not generate purge(): {generated}"
    );
}

#[test]
fn repository_macro_soft_delete_purge_issues_hard_delete() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("diesel :: delete"),
        "purge() must issue a hard DELETE FROM: {generated}"
    );
}

#[test]
fn repository_macro_soft_delete_only_deleted_filters_is_not_null() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("is_not_null"),
        "only_deleted() must filter rows where deleted_at IS NOT NULL: {generated}"
    );
}

#[test]
fn repository_macro_soft_delete_find_by_id_excludes_deleted_rows() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // Locate find_by_id impl and check it has the is_null filter.
    let find_by_id = generated
        .find("async fn find_by_id")
        .expect("find_by_id must be generated");
    let section = &generated[find_by_id..find_by_id + 400];
    assert!(
        section.contains("is_null"),
        "find_by_id must filter deleted_at IS NULL: {section}"
    );
}

#[test]
fn repository_macro_soft_delete_find_all_impl_filters_deleted_rows() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let find_all = generated
        .find("async fn find_all")
        .expect("find_all must be generated");
    let section = &generated[find_all..find_all + 400];
    assert!(
        section.contains("is_null"),
        "find_all impl must filter deleted_at IS NULL: {section}"
    );
}

#[test]
fn repository_macro_soft_delete_count_filters_deleted_rows() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let count_pos = generated
        .find("async fn count")
        .expect("count must be generated");
    let section = &generated[count_pos..count_pos + 400];
    assert!(
        section.contains("is_null"),
        "count impl must filter deleted_at IS NULL: {section}"
    );
}

#[test]
fn repository_macro_soft_delete_exists_by_id_filters_deleted_rows() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let exists_pos = generated
        .find("async fn exists_by_id")
        .expect("exists_by_id must be generated");
    let section = &generated[exists_pos..exists_pos + 800];
    assert!(
        section.contains("is_null"),
        "exists_by_id impl must filter deleted_at IS NULL: {section}"
    );
}

/// #2854: every generated read must project the model's own column list
/// (`Model::as_select()`) instead of decoding the table's physical column
/// order positionally. A model whose field order differs from its `table!`
/// column order would otherwise come back with fields swapped.
#[test]
fn repository_macro_reads_project_model_as_select() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    for signature in ["async fn find_all", "async fn find_by_id"] {
        let body = generated_fn(&generated, signature);
        assert!(
            body.contains("select (Post :: as_select ())"),
            "{signature} must select Post::as_select(): {body}"
        );
    }
}

/// #2854: `INSERT`/`UPDATE ... RETURNING` must project the model's own
/// column list instead of decoding `RETURNING *` positionally into the
/// model — same hazard as the reads, on the write side. `update` gets the list
/// from `__update_returning!`, which the `repository_column_order` test runs.
#[test]
fn repository_macro_writes_return_model_as_select() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    for (signature, returning) in [
        ("async fn save", "returning (Post :: as_select ())"),
        ("async fn update", ":: autumn_web :: __update_returning !"),
    ] {
        let body = generated_fn(&generated, signature);
        assert!(
            body.contains(returning),
            "{signature} must return Post::as_select(): {body}"
        );
    }
}

/// The generated text for one `async fn`, from its signature to the start of
/// the next one (or end of input).
///
/// Assertions used to slice a fixed byte count after the signature, which
/// made them depend on how much *unrelated* text (attributes, `use` lines)
/// the expansion happened to emit first — adding a justified `#[allow(...)]`
/// silently pushed the asserted token out of the window and failed a test
/// whose subject had not changed. Scope by function instead.
fn generated_fn<'a>(generated: &'a str, signature: &str) -> &'a str {
    let start = generated
        .find(signature)
        .unwrap_or_else(|| panic!("{signature} must be generated"));
    let rest = &generated[start + signature.len()..];
    let end = rest
        .find("async fn ")
        .map_or(generated.len(), |off| start + signature.len() + off);
    &generated[start..end]
}

// ── #1325 counter caches ──────────────────────────────────────────────
//
// Whether a model has a counter cache is a runtime fact, since `#[model]` and
// `#[repository]` are separate proc-macro invocations, so the maintenance calls
// are emitted unconditionally and resolve to a no-op for a model without one.
// These assertions pin that they are emitted at all, on the right method, and —
// for the paths that were transaction-free — that the transactional twin sits
// behind the `HAS_COUNTER_CACHES` const, so the single-statement path stays
// reachable.

#[test]
fn save_increments_after_the_insert() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = generated_fn(&generated, "async fn save (");
    assert!(
        section.contains("counter_cache_after_insert"),
        "save must maintain counter caches: {section}"
    );
    assert!(
        section.contains("HAS_COUNTER_CACHES"),
        "the transaction-free save path must still consult the const: {section}"
    );
    assert!(
        section.contains("maybe_immediate_transaction"),
        "the counter-cached save path must open a transaction only when the const \
         is set, through one shared body: {section}"
    );
}

#[test]
fn update_captures_before_and_moves_after() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = generated_fn(&generated, "async fn update (");
    assert!(
        section.contains("counter_cache_capture_fks"),
        "update must snapshot the foreign keys before the UPDATE: {section}"
    );
    assert!(
        section.contains("counter_cache_after_update"),
        "update must move the counters after the UPDATE: {section}"
    );
}

#[test]
fn delete_by_id_decrements_before_the_delete() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let section = generated_fn(&generated, "async fn delete_by_id");
    let decrement = section
        .find("counter_cache_before_delete_by_id")
        .expect("delete_by_id must decrement counter caches");
    let delete = section
        .find("diesel :: delete")
        .expect("delete_by_id must issue a DELETE");
    assert!(
        decrement < delete,
        "the decrement must run BEFORE the row is removed — it resolves the \
         parent from the still-present child row: {section}"
    );
}

#[test]
fn soft_delete_repositories_maintain_counters_on_delete_and_restore() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated_fn(&generated, "async fn delete_by_id")
            .contains("counter_cache_before_delete_by_id"),
        "a soft delete decrements too"
    );
    assert!(
        generated_fn(&generated, "async fn restore").contains("counter_cache_before_restore_by_id"),
        "restore puts the count back"
    );
    assert!(
        generated_fn(&generated, "async fn purge").contains("counter_cache_before_delete_by_id"),
        "purge decrements, guarded so a purge after a soft delete does not double-count"
    );
}

#[test]
fn bulk_methods_maintain_counters() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(
        generated_fn(&generated, "async fn save_many (")
            .contains("counter_cache_after_insert_many"),
        "save_many folds each chunk into one delta per parent"
    );
    assert!(
        generated_fn(&generated, "async fn delete_many")
            .contains("counter_cache_before_delete_many"),
        "delete_many decrements every affected parent"
    );
    let update_many = generated_fn(&generated, "async fn update_many");
    assert!(
        update_many.contains("counter_cache_capture_fks_many")
            && update_many.contains("counter_cache_after_update_many"),
        "update_many captures the batch's foreign keys and diffs each record: {update_many}"
    );
}

#[test]
fn the_dependent_cascade_maintains_the_children_own_counters() {
    let generated = repository_macro(
        quote! { Comment, dependent(PgReplyRepository, fk = "comment_id", on_delete = destroy) },
        quote! { pub trait CommentRepository {} },
    )
    .to_string();
    // The cascade removes THIS model's rows on a parent's behalf; those rows
    // may be counter-cached children of some other parent.
    assert!(
        generated.contains("counter_cache_before_delete_by_id"),
        "the destroy cascade must move each child's own counters"
    );
    assert!(
        generated.contains("counter_cache_before_delete_many"),
        "delete_all / nullify resolve the ids first and decrement in bulk"
    );
}

#[test]
fn recompute_methods_are_always_generated() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(
        generated.contains("recompute_counter_caches")
            && generated.contains("recompute_counter_caches_for"),
        "the repair surface is emitted for every repository (a no-op without specs)"
    );
    assert!(
        generated.contains("counter_cache_recompute"),
        "recompute must delegate to the runtime helper"
    );
}

#[test]
fn repository_macro_soft_delete_delete_by_id_targets_only_non_deleted() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let section = generated_fn(&generated, "async fn delete_by_id");
    assert!(
        section.contains("is_null"),
        "delete_by_id soft-delete UPDATE must add deleted_at IS NULL guard: {section}"
    );
}

#[test]
fn repository_macro_soft_delete_hooked_prefetch_applies_sd_filter() {
    // With hooks, the prefetch SELECT must include deleted_at IS NULL so
    // before_delete only fires for actually-deletable rows.
    let generated = repository_macro(
        quote! { Post, soft_delete, hooks = PostHooks },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // Locate the prefetch (before_delete context load) inside the
    // transaction block - search for the for_update call site.
    let prefetch_pos = generated
        .find("for_update")
        .expect("hooked delete must generate a for_update prefetch");
    // The is_null filter must appear BEFORE for_update in the chain.
    let preamble = &generated[..prefetch_pos];
    let last_is_null = preamble.rfind("is_null");
    assert!(
        last_is_null.is_some(),
        "hooked prefetch must apply deleted_at IS NULL before for_update: {preamble}"
    );
}

#[test]
fn repository_macro_soft_delete_derived_delete_uses_update_not_hard_delete() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {
            fn delete_by_title(title: String);
        } },
    )
    .to_string();

    // The derived delete_by_title impl (not the trait signature) must be
    // an UPDATE that sets deleted_at, not a hard DELETE FROM.
    let section = generated_fn(&generated, "async fn delete_by_title");
    assert!(
        section.contains("deleted_at"),
        "derived delete_by_title must reference deleted_at in soft-delete mode: {section}"
    );
}

// ── #1379: normalization wiring in the repository codegen ─────────────

#[test]
fn repository_macro_derived_finder_normalizes_string_lookup_arg() {
    // AC3: a derived `find_by_email` must canonicalize its String argument
    // through the model's `NormalizedModel` impl before filtering, so
    // `find_by_email("FOO@X.COM")` matches the stored `foo@x.com` row.
    let generated = repository_macro(
        quote! { User },
        quote! { pub trait UserRepository {
            fn find_by_email(email: String) -> Vec<User>;
        } },
    )
    .to_string();
    assert!(
        generated.contains("SpezLookup :: < User >"),
        "derived finder must normalize its String lookup argument: {generated}"
    );
}

#[test]
fn repository_macro_save_normalizes_new_input() {
    // AC2: the insert path (`save`/`save_many`) normalizes the `New*` input
    // before the `before_create` hook and the DB write.
    let generated =
        repository_macro(quote! { User }, quote! { pub trait UserRepository {} }).to_string();
    assert!(
        generated.contains("SpezNormalize (new)) . spez_normalize_insert ()"),
        "save must normalize the New input before persisting: {generated}"
    );
    assert_eq!(
        generated
            .matches("SpezNormalize (new)) . spez_normalize_insert_many ()")
            .count(),
        2,
        "save_many and save_many_skip_invalid must normalize each New input: {generated}"
    );
}

#[test]
fn repository_macro_insert_probe_checks_noop_marker_first() {
    // #2692: every `New*` implements `Normalize`, so the clone arm alone
    // would always win. The probe starts at `&&SpezNormalize` so the
    // `NormalizeNoop` arm wins first and returns the borrow (#2634).
    let generated =
        repository_macro(quote! { User }, quote! { pub trait UserRepository {} }).to_string();
    // One `&` lets the clone arm win for every generated `New*`.
    assert_eq!(
        generated.matches("SpezNormalize (new)").count(),
        generated
            .matches("(&& :: autumn_web :: normalize :: SpezNormalize (new))")
            .count(),
        "every insert probe must start at `&&SpezNormalize`: {generated}"
    );
    assert_eq!(
        generated
            .matches("(&& :: autumn_web :: normalize :: SpezNormalize (new))")
            .count(),
        3,
        "save, save_many and save_many_skip_invalid must each probe once: {generated}"
    );
    assert!(
        generated.contains("SpezNormalizeNoop as _"),
        "save must import the no-op arm: {generated}"
    );
    assert!(
        generated.contains("SpezNormalizeManyNoop as _"),
        "save_many must import the no-op arm: {generated}"
    );

    let generated = repository_macro(
        quote! { Post },
        quote! {
            pub trait PostRepository {
                fn find_or_create_by_slug(&self, slug: String, new: &NewPost);
            }
        },
    )
    .to_string();
    let start = generated
        .find("pub async fn find_or_create_by_slug")
        .expect("must generate find_or_create_by_slug");
    assert!(
        generated[start..].contains("pub async fn preload"),
        "`preload` must follow, or the section runs to the end: {generated}"
    );
    let section = section_between(
        &generated,
        "pub async fn find_or_create_by_slug",
        "pub async fn preload",
    );
    assert!(
        section.contains(
            "(&& :: autumn_web :: normalize :: SpezNormalize (new)) . spez_normalize_insert ()"
        ) && section.contains("SpezNormalizeNoop as _"),
        "find_or_create_by_* must use the three-arm probe: {section}"
    );
}

#[test]
fn repository_macro_after_hook_failure_records_message_not_display() {
    // #2596: an immediate after-hook failure stores the hook's `AutumnError`
    // via `message()` (the bare title, e.g. "Validation failed"), matching
    // the deferred commit-hook worker path — not via `Display`, which
    // appends the field list for validation errors and would store a
    // different string for the same logical failure. The recording sites
    // only exist with `commit_hooks = true`, so both configs enable it.
    for attr in [
        quote! { Post, hooks = PostHooks, commit_hooks = true },
        quote! { Post, hooks = PostHooks, commit_hooks = true, tenant_scoped },
    ] {
        let label = attr.to_string();
        let generated = repository_macro(attr, quote! { pub trait PostRepository {} }).to_string();
        assert!(
            generated.contains("__autumn_error . message ()"),
            "`{label}` must record the hook failure with message(): {generated}"
        );
        assert!(
            !generated.contains("format ! (\"{__autumn_error}\")"),
            "`{label}` must not stringify the hook error with Display: {generated}"
        );
    }
}

#[test]
fn repository_macro_soft_delete_cursor_page_applies_sd_filter() {
    let generated = repository_macro(
        quote! { Post, soft_delete, cursor_key = created_at },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let cursor_pos = generated
        .find("async fn cursor_page")
        .expect("cursor_page impl must be generated");
    // Scope to the method body: the next `async fn` ends it. A fixed-width
    // window breaks when the body gains a long item, such as the #1771
    // confidential-column assertion.
    let body = &generated[cursor_pos..];
    let section = body[1..]
        .find("async fn ")
        .map_or(body, |end| &body[..=end]);
    assert!(
        section.contains("is_null"),
        "cursor_page impl must apply deleted_at IS NULL filter in soft-delete mode: {section}"
    );
}

#[test]
fn repository_macro_soft_delete_generates_page_only_deleted_method() {
    let generated = repository_macro(
        quote! { Post, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("page_only_deleted"),
        "soft_delete must generate a page_only_deleted() method: {generated}"
    );
}

// ── Tenant Scoped generation (issue #695) ───────────────────

#[test]
fn parse_repo_args_recognizes_tenant_scoped_flag() {
    let tokens: proc_macro2::TokenStream = "Post, tenant_scoped".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert!(
        config.tenant_scoped,
        "tenant_scoped flag must be stored on RepoConfig"
    );
}

#[test]
fn tenant_scoped_config_is_false_by_default() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(
        !config.tenant_scoped,
        "tenant_scoped must default to false when not specified"
    );
}

#[test]
fn repository_macro_tenant_scoped_generates_across_tenants() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("across_tenants"),
        "tenant_scoped must generate an across_tenants() method on the struct: {generated}"
    );
}

// ── Versioned history (issue #700) ─────────────────────────────

#[test]
fn parse_repo_args_recognizes_versioned_flag() {
    let tokens: proc_macro2::TokenStream = "Post, versioned = true".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert!(
        config.versioned,
        "versioned = true flag must be stored on RepoConfig"
    );
}

#[test]
fn versioned_config_is_false_by_default() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(
        !config.versioned,
        "versioned must default to false when not specified"
    );
}

#[test]
fn parse_repo_args_versioned_false_explicitly() {
    let tokens: proc_macro2::TokenStream = "Post, versioned = false".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(!config.versioned, "versioned = false must remain false");
}

#[test]
fn repository_macro_versioned_generates_history_method() {
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("version_history") || generated.contains("versioned"),
        "versioned = true must generate version-history-related code: {generated}"
    );
}

#[test]
fn repository_macro_versioned_registers_framework_migration_descriptor() {
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("VersionedRepositoryDescriptor"),
        "versioned repositories must register a link-time descriptor so app startup installs the version-history migration: {generated}"
    );
}

#[test]
fn repository_macro_versioned_generates_versioned_record_impl() {
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("VersionedRecord"),
        "versioned = true must generate impl VersionedRecord for Post: {generated}"
    );
    assert!(
        generated.contains("version_table_name"),
        "generated VersionedRecord impl must include version_table_name: {generated}"
    );
    assert!(
        generated.contains("version_sensitive_columns"),
        "generated VersionedRecord impl must include version_sensitive_columns: {generated}"
    );
}

#[test]
fn repository_macro_tenant_scoped_versioned_stores_tenant_id_in_history() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("tenant_id : __vh_tenant_id")
            && generated.contains("__vh_tenant_id")
            && generated.contains("version_tenant_id"),
        "tenant-scoped history writes must persist tenant_id for fail-closed history reads: {generated}"
    );
}

#[test]
fn repository_macro_tenant_scoped_version_history_filters_current_tenant() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("current_tenant_string")
            && generated.contains("tenant_id = $3")
            && generated.contains("self . across_tenants"),
        "tenant-scoped version_history must default to the current tenant and only bypass through across_tenants(): {generated}"
    );
}

/// #1996: the version-history writer and reader must fork through
/// `backend_select!` so a `versioned = true` repository runs on `SQLite`.
///
/// The Postgres arm keeps its `::jsonb` / `::bigint` / `::timestamptz` /
/// `changes::text` casts and the `Timestamptz` diesel type verbatim; the
/// `SQLite` arm drops every cast (JSON is stored as TEXT) and names
/// `TimestamptzSqlite` (there is no `FromSql<Timestamptz, Sqlite>`), and the
/// writer additionally binds `recorded_at` so TEXT range comparisons stay
/// monotonic. This assertion pins each of those forks in the generated tokens.
#[test]
fn repository_macro_versioned_history_forks_sqlite_dialect() {
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // Both the writer and the reader route through the backend seam.
    assert!(
        generated.contains("backend_select ! { pg =>"),
        "versioned repository must emit a backend_select! fork: {generated}"
    );

    // ── Write path ────────────────────────────────────────────────
    // The INSERT itself — and with it the pg/sqlite fork that keeps the
    // `$7::jsonb` cast on Postgres and binds `recorded_at` explicitly on
    // SQLite — now lives in `autumn_web::version_history`, so it is compiled
    // once rather than at each of this macro's ~30 write sites. What the
    // generated code still owes is the call.
    let write_pos = generated
        .find("append_version_history")
        .expect("versioned repository must write history");
    let write_section = &generated[write_pos..];
    // The call has to carry everything the row needs, computed from the
    // model: the table, the tenant, the record id, the op, the actor, the
    // request id, and the serialized column diff. The statement's own shape
    // — the `$7::jsonb` cast on Postgres, the explicit eighth `recorded_at`
    // bind on SQLite — is asserted in `autumn_web::version_history`'s own
    // tests, next to the SQL it describes.
    for field in [
        "table_name : \"posts\"",
        "tenant_id : __vh_tenant_id",
        "record_id : __vh_record_id",
        "op : :: autumn_web :: version_history :: VersionOp :: Insert",
        "actor : __vh_actor ,",
        "request_id : __vh_request_id",
        "changes_json : __vh_changes_str . as_str ()",
    ] {
        assert!(
            write_section.contains(field),
            "the version-history call must pass `{field}`: {write_section}"
        );
    }

    // ── Read path (SQLite arm drops every Postgres cast) ──────────
    assert!(
        generated.contains("SELECT COUNT(*) AS count"),
        "the SQLite count arm must drop the ::bigint cast: {generated}"
    );
    assert!(
        generated.contains("($3 IS NULL OR tenant_id = $3)"),
        "the SQLite read arm must drop the $3::text tenant cast: {generated}"
    );
    assert!(
        generated.contains("($4 IS NULL OR recorded_at >= $4)")
            && generated.contains("($5 IS NULL OR recorded_at <= $5)"),
        "the SQLite read arm must drop the ::timestamptz range casts: {generated}"
    );
    // The SQLite read arm must name TimestamptzSqlite (there is no
    // FromSql<Timestamptz, Sqlite>) for the recorded_at column type and the
    // range-filter binds.
    assert!(
        generated.contains("TimestamptzSqlite"),
        "the SQLite read arm must use TimestamptzSqlite: {generated}"
    );

    // The Postgres arm must still carry its casts verbatim (no regression).
    assert!(
        generated.contains("SELECT COUNT(*)::bigint AS count")
            && generated.contains("($3::text IS NULL OR tenant_id = $3)")
            && generated.contains("($4::timestamptz IS NULL OR recorded_at >= $4)")
            && generated.contains("changes::text AS changes"),
        "the Postgres read arm must keep its ::bigint/::text/::timestamptz/changes::text casts: {generated}"
    );
}

#[test]
fn repository_macro_searchable_forks_sqlite_fts5() {
    // #1910: the full-text search codegen must fork into pg/sqlite
    // `backend_select!` arms. Postgres keeps tsvector ranked search; SQLite
    // queries an external-content FTS5 virtual table (`"<table>__fts"`),
    // MATCH-filtered and bm25-ranked over SEARCH_FIELDS.
    let generated = repository_macro(
        quote! { Post, searchable },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // The search methods must route through the backend seam.
    assert!(
        generated.contains("backend_select ! { pg =>"),
        "a searchable repository must emit a backend_select! fork: {generated}"
    );

    // ── SQLite arm: FTS5 MATCH + bm25, no LIKE / tsvector functions ──
    assert!(
        generated.contains("{tbl}__fts") && generated.contains("MATCH $1"),
        "the SQLite search arm must MATCH against the FTS5 virtual table: {generated}"
    );
    assert!(
        generated.contains("bm25(\\\"{tbl}__fts\\\""),
        "the SQLite search arm must rank with bm25 over the FTS5 table: {generated}"
    );
    // Codex P2 (#1910): every base-table column referenced across the FTS
    // JOIN must be qualified with the base table (`"{tbl}".<col>`), or a
    // model that marks a base column (e.g. `tenant_id`) `#[searchable]`
    // would make SQLite raise `ambiguous column name`. The selected id and
    // the bm25 tiebreak id are both base-table-qualified.
    assert!(
        generated.contains("SELECT \\\"{tbl}\\\".id FROM \\\"{tbl}\\\""),
        "the SQLite search select must qualify id against the base table: {generated}"
    );
    assert!(
        generated.contains("\\\"{tbl}\\\".id DESC"),
        "the SQLite bm25 tiebreak must qualify id against the base table: {generated}"
    );
    assert!(
        generated.contains("SEARCH_FIELDS"),
        "the SQLite search arm must derive its bm25 weights from SEARCH_FIELDS: {generated}"
    );
    assert!(
        generated.contains("sqlite_fts5_match_query"),
        "the SQLite search arm must sanitize the MATCH query (fail-closed): {generated}"
    );
    assert!(
        !generated.contains("LIKE $1 ESCAPE"),
        "the SQLite search arm must NOT keep the old LIKE fallback: {generated}"
    );

    // ── Postgres arm: tsvector ranked search preserved (no regression) ──
    assert!(
        generated.contains("websearch_to_tsquery"),
        "the Postgres search arm must keep websearch_to_tsquery: {generated}"
    );
    assert!(
        generated.contains("ts_rank_cd"),
        "the Postgres search arm must keep ts_rank_cd ranking: {generated}"
    );
}

#[test]
fn repository_search_page_reads_page_and_total_in_one_pg_statement() {
    // On Postgres the ranked page carries the match total as COUNT(*) OVER (),
    // so search_page reads the match set once. The COUNT stays only as the
    // fallback for a page past the end, which has no row to carry the total.
    // The owner-scoped variant does the same, with the owner filter inside the
    // subquery.
    for (label, attr) in [
        ("searchable", quote! { Post, searchable }),
        (
            "tenant",
            quote! { Post, tenant_scoped, soft_delete, searchable },
        ),
        ("owner", quote! { Post, owner = author_id, searchable }),
    ] {
        let generated = repository_macro(attr, quote! { pub trait PostRepository {} }).to_string();
        let method = if label == "owner" {
            "async fn search_page_scoped"
        } else {
            "async fn search_page"
        };
        let pos = generated.find(method).expect("search_page impl present");
        let body = &generated[pos..(pos + 30000).min(generated.len())];
        let pg_end = body.find("sqlite =>").expect("sqlite arm present");
        let pg = &body[..pg_end];
        assert!(
            pg.contains(
                "SELECT id, COUNT(*) OVER ()::bigint AS total FROM (SELECT id, \
                 ts_rank_cd(search_vector, websearch_to_tsquery($1::regconfig, $2)) AS score FROM"
            ),
            "`{label}`: the pg page must carry the total as a window count: {pg}"
        );
        assert!(
            pg.contains("\" OFFSET 0) AS hits ORDER BY score DESC, id DESC\""),
            "`{label}`: the pg page must keep the subquery fenced and the id tiebreak: {pg}"
        );
        assert!(
            pg.contains("None if offset == 0 => 0"),
            "`{label}`: an empty first page must report zero without a COUNT: {pg}"
        );
        let fallback = pg
            .find("SELECT COUNT(*) AS count")
            .expect("the COUNT fallback must remain for a page past the end");
        assert!(
            fallback > pg.find("None if offset == 0").expect("empty-page arm"),
            "`{label}`: the COUNT must run only in the past-the-end arm: {pg}"
        );
        assert_eq!(
            pg.matches("ORDER BY ts_rank_cd").count(),
            0,
            "`{label}`: search_page must not run the old separate ranked id SELECT: {pg}"
        );
    }
}

#[test]
fn repository_macro_tenant_scoped_searchable_filters_tenant_in_both_arms() {
    // #1910: tenant isolation is load-bearing — BOTH the pg (tsvector) and
    // sqlite (FTS5) arms must carry the `tenant_id = $n` predicate so a search
    // never crosses tenants on either backend. The pg arm binds tenant at $3;
    // the sqlite arm renumbers to $2 (the FTS5 MATCH string is $1).
    let generated = repository_macro(
        quote! { Post, tenant_scoped, searchable },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("AND tenant_id = $3"),
        "the Postgres search arm must filter tenant_id = $3: {generated}"
    );
    // Codex P2 (#1910): the SQLite tenant predicate must be base-table-
    // qualified (`"{tbl}".tenant_id`) so a searchable `tenant_id` column
    // (which also lands on `<table>__fts`) doesn't make it ambiguous under
    // the FTS JOIN. The predicate survives — only the qualification changes.
    assert!(
        generated.contains("AND \\\"{tbl}\\\".tenant_id = $2"),
        "the SQLite search arm must filter \"{{tbl}}\".tenant_id = $2: {generated}"
    );
    // The pg arm still ranks with tsvector; the sqlite arm still MATCHes FTS5.
    assert!(
        generated.contains("websearch_to_tsquery") && generated.contains("MATCH $1"),
        "both search arms must survive tenant scoping: {generated}"
    );
}

#[test]
fn repository_macro_owner_scoped_searchable_forks_sqlite_fts5() {
    // #1910: the owner-scoped search_page_scoped (#1841) path must fork too,
    // and the owner filter must survive in BOTH arms so an owner-scoped search
    // never leaks another user's rows. pg binds owner at $3; sqlite renumbers
    // the owner filter to $2 (FTS5 MATCH string is $1).
    let generated = repository_macro(
        quote! { Post, owner = user_id, searchable },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("search_page_scoped"),
        "an owner-scoped searchable repository must emit search_page_scoped: {generated}"
    );
    // Postgres owner filter (ranked) and SQLite owner filter (FTS5 MATCH).
    assert!(
        generated.contains("AND user_id = $3"),
        "the Postgres owner-scoped arm must filter user_id = $3: {generated}"
    );
    // Codex P2 (#1910): the SQLite owner predicate must be base-table-
    // qualified (`"posts"."user_id"`) so a searchable owner column doesn't
    // collide with the `<table>__fts` side of the JOIN. The owner filter
    // survives — only the qualification changes.
    assert!(
        generated.contains("AND \\\"posts\\\".\\\"user_id\\\" = $2"),
        "the SQLite owner-scoped arm must filter \"posts\".\"user_id\" = $2: {generated}"
    );
    assert!(
        generated.contains("websearch_to_tsquery") && generated.contains("MATCH $1"),
        "both owner-scoped search arms must be present: {generated}"
    );
}

#[test]
fn repository_macro_versioned_update_locks_before_history_diff_without_expected_version() {
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // The versioned-update load was reshaped: a single `load_query` is now
    // declared once, and the no-expected-version arm is the `else` branch that
    // loads the before image through the `maybe_for_update!` lock seam
    // (`FOR UPDATE` on Postgres, a plain read on `SQLite`) instead of a bare
    // `.for_update()` chain. That branch must still lock the row before the
    // history diff (`INSERT INTO _autumn_version_history`) is computed.
    let no_expected_branch = generated
        .find("} else { :: autumn_web :: maybe_for_update ! (load_query . select (Post :: as_select ()))")
        .expect("versioned update should have a no-expected-version load branch");
    let section = &generated[no_expected_branch..];
    let lock_pos = section
        .find("maybe_for_update ! (load_query . select (Post :: as_select ()))")
        .expect("versioned update must lock the row (maybe_for_update! seam) before computing history diff");
    let first_pos = section
        .find(". first :: < Post >")
        .expect("versioned update should load the row before applying the update");
    let history_pos = section
        .find("append_version_history")
        .expect("versioned update should write history");

    assert!(
        lock_pos < first_pos && first_pos < history_pos,
        "versioned update must lock (maybe_for_update! → FOR UPDATE on Postgres) before loading the before image and writing history: {section}"
    );
}

#[test]
fn repository_macro_versioned_upsert_many_locks_keys_before_history_snapshot() {
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let lock_pos = generated
        .find("pg_advisory_xact_lock")
        .expect("versioned upsert_many must lock logical upsert keys before pre-reading rows");
    let upsert_section = &generated[lock_pos..];
    let load_pos = upsert_section
        .find("let existing_rows =")
        .expect("versioned upsert_many should load existing rows before writing history");
    let before_map_pos = upsert_section
        .find("let __vh_before_map")
        .expect("versioned upsert_many should snapshot before images for history");
    let history_pos = upsert_section
        .find("Self :: __autumn_history_flush")
        .expect("versioned upsert_many should write history entries");

    assert!(
        load_pos < before_map_pos && before_map_pos < history_pos,
        "versioned upsert_many must serialize keys before classifying insert/update history: {generated}"
    );
    assert!(
        generated.contains("repository_upsert_advisory_lock_key"),
        "versioned upsert_many must derive stable advisory lock keys through the runtime helper: {generated}"
    );
}

#[test]
fn repository_macro_versioned_upsert_many_locks_all_keys_before_chunk_loop() {
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let lock_pos = generated
        .find("pg_advisory_xact_lock")
        .expect("versioned upsert_many must acquire advisory locks");
    let chunk_loop_pos = generated
        .find("records . chunks (chunk_size)")
        .expect("versioned upsert_many should still chunk database writes");

    assert!(
        lock_pos < chunk_loop_pos,
        "versioned upsert_many must acquire all advisory locks in global sorted order before chunking: {generated}"
    );
    assert!(
        generated.contains("records . iter () . map (| r | r . id)"),
        "versioned upsert_many lock set must be collected from all input records, not the current chunk: {generated}"
    );
}

#[test]
fn repository_macro_versioned_upsert_many_gates_advisory_lock_to_postgres_only() {
    // Bug 1 (#1996, PR #2021): `pg_advisory_xact_lock` is a Postgres-only
    // function; emitting it unconditionally made versioned `upsert_many` fail
    // at runtime on SQLite. The advisory-lock acquisition must now sit inside
    // a `backend_select!` whose `pg` arm holds it and whose `sqlite` arm is
    // empty — SQLite is single-writer, so the serialization is already
    // guaranteed and nothing must be acquired.
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let select_pos = generated
        .find("backend_select")
        .expect("versioned upsert_many must wrap the advisory lock in a backend_select!");
    let lock_pos = generated
        .find("pg_advisory_xact_lock")
        .expect("versioned upsert_many must still acquire the advisory lock on Postgres");
    assert!(
        select_pos < lock_pos,
        "the advisory lock must be emitted inside the backend_select! (pg arm), not before it: {generated}"
    );
    // The `pg =>` selector must precede the advisory lock, proving it lives in
    // the Postgres arm (skipped on SQLite where the arm is empty).
    let pg_arm_pos = generated[select_pos..]
        .find("pg =>")
        .map(|p| select_pos + p)
        .expect("backend_select! must have a pg arm");
    assert!(
        pg_arm_pos < lock_pos,
        "pg_advisory_xact_lock must be inside the `pg =>` arm of the backend_select!: {generated}"
    );
}

#[test]
fn repository_macro_tenant_scoped_upsert_many_reconciles_dropped_rows_fail_closed() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // The tenant-scoped path must NOT emit the old `!has_lock` partial
    // rejection — a cross-tenant-filtered row is dropped by the SQL
    // ON CONFLICT ... WHERE tenant_id = $t predicate and must stay silent,
    // matching single-op cross-tenant scoping and sibling update_many/delete_many.
    assert!(
        !generated.contains("! has_lock && upserted . len () != records . len ()"),
        "tenant-scoped upsert_many must not loudly reject cross-tenant-filtered partial upserts: {generated}"
    );

    // (a) #1963 + Codex P2 fail-closed reconciliation: on a drop, the
    // tenant-scoped path re-selects the DROPPED ids UNDER THE CURRENT TENANT
    // SCOPE and only then decides. The distinctive reconciliation tokens must
    // be present.
    assert!(
        generated.contains("__autumn_dropped_ids") && generated.contains("__autumn_still_present"),
        "tenant-scoped upsert_many must emit the drop-triggered tenant-scoped reconciliation: {generated}"
    );

    // (b) It must NOT be the OLD blanket "409 on ANY size mismatch" behavior:
    // the size-mismatch guard must lead into a tenant-scoped RE-SELECT of the
    // dropped ids BEFORE any Conflict is returned — i.e. the ordering is
    //   guard  <  dropped-id computation  <  tenant re-select  <  Conflict return
    // and a `tenant_id . eq` tenant filter sits inside that reconciliation.
    let guard_pos = generated
        .find("has_lock && upserted . len () != records . len ()")
        .expect("reconciliation must be guarded by the size-mismatch check");
    let dropped_pos = generated
        .find("__autumn_dropped_ids")
        .expect("reconciliation must compute the dropped ids");
    let still_present_pos = generated
        .find("__autumn_still_present")
        .expect("reconciliation must re-select the dropped ids under tenant scope");
    // The Conflict returned by the reconciliation is the one that appears
    // AFTER the tenant re-select (the earlier Conflict is the pre-upsert
    // detector). Its presence proves we fail closed on a genuine same-tenant
    // lock conflict discovered post-upsert.
    let recon_conflict_rel = generated[still_present_pos..]
        .find("RepositoryError :: Conflict")
        .expect("reconciliation must fail closed with a Conflict once a dropped row is still present under the tenant");
    let recon_conflict_pos = still_present_pos + recon_conflict_rel;
    assert!(
        guard_pos < dropped_pos
            && dropped_pos < still_present_pos
            && still_present_pos < recon_conflict_pos,
        "reconciliation must re-select dropped ids under tenant scope before returning a Conflict: {generated}"
    );
    // The reconciliation's re-select must be tenant-scoped (a second
    // `tenant_id . eq` filter and a FOR UPDATE lock sit between the guard and
    // the Conflict return), so a cross-tenant row is filtered out and cannot
    // reintroduce the #1963 false positive.
    let recon_body = &generated[guard_pos..recon_conflict_pos];
    assert!(
        recon_body.contains("tenant_id . eq") && recon_body.contains("for_update"),
        "reconciliation re-select must filter by tenant and lock FOR UPDATE: {generated}"
    );

    // (c) Genuine same-tenant optimistic-lock conflicts are ALSO caught up
    // front by the PRE-upsert per-row lock detector (operating on the
    // tenant-filtered, FOR UPDATE `existing_rows`), which must remain present.
    // `incoming_lock != db_lock` is unique to that pre-upsert detector.
    assert!(
        generated.contains("incoming_lock != db_lock")
            && generated.contains("expected_version : incoming_lock"),
        "tenant-scoped upsert_many must retain the pre-upsert optimistic-lock conflict detector: {generated}"
    );

    // (d) The NON-tenant branch is unchanged: it still emits the coarse
    // post-upsert size check with its `conflict_msg`. (Generated from a
    // non-tenant-scoped versioned repo so the `else` branch is selected.)
    let non_tenant = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        non_tenant.contains("has_lock && upserted . len () != records . len ()")
            && non_tenant.contains("potential lock-version/optimistic lock conflict"),
        "non-tenant upsert_many must retain its coarse post-upsert size check: {non_tenant}"
    );
}

#[test]
fn repository_macro_tenant_scoped_versioned_tenant_id_handles_optional_string() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        !generated.contains("self . tenant_id . as_str"),
        "tenant-scoped VersionedRecord must not assume tenant_id is a bare String: {generated}"
    );
    assert!(
        generated.contains("VersionTenantIdValue :: version_tenant_id (& self . tenant_id)"),
        "tenant-scoped VersionedRecord must delegate tenant_id extraction to the runtime helper: {generated}"
    );
}

#[test]
fn repository_macro_versioned_sensitive_columns_parsed_from_attr() {
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! {
            #[version_history(sensitive = ["password_digest", "reset_token"])]
            pub trait PostRepository {}
        },
    )
    .to_string();

    assert!(
        generated.contains("password_digest"),
        "sensitive columns must appear in the generated VersionedRecord impl: {generated}"
    );
    assert!(
        generated.contains("reset_token"),
        "all sensitive columns must appear in the generated VersionedRecord impl: {generated}"
    );
}

#[test]
fn repository_macro_versioned_sensitive_columns_merged_from_multiple_attrs() {
    // Columns split across two #[version_history(...)] attrs must all appear.
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! {
            #[version_history(sensitive = ["password_digest"])]
            #[version_history(sensitive = ["api_key"])]
            pub trait PostRepository {}
        },
    )
    .to_string();

    assert!(
        generated.contains("password_digest"),
        "first attr sensitive columns must be present: {generated}"
    );
    assert!(
        generated.contains("api_key"),
        "second attr sensitive columns must be present: {generated}"
    );
}

#[test]
fn repository_macro_versioned_non_string_in_sensitive_is_compile_error() {
    // A non-string element (e.g. a bare identifier instead of a quoted
    // string) must produce a compile error rather than silently being
    // skipped and leaving the column unredacted.
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! {
            #[version_history(sensitive = [password_digest])]
            pub trait PostRepository {}
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error"),
        "non-string element in sensitive list must produce a compile error: {generated}"
    );
    // The compile_error must not also produce a working VersionedRecord impl
    // (version_table_name is only present in the generated impl block).
    assert!(
        !generated.contains("version_table_name"),
        "a compile-error output must not also contain a working impl: {generated}"
    );
}

#[test]
fn repository_macro_versioned_typo_in_sensitive_attr_is_compile_error() {
    // A typo in the key name (e.g. "sensitve") must NOT silently compile
    // and leave sensitive columns unredacted.  The macro must emit a
    // compile_error token stream so the build fails with a clear message.
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! {
            #[version_history(sensitve = ["password_digest"])]
            pub trait PostRepository {}
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error") || generated.contains("unknown version_history"),
        "typo in sensitive attribute must produce a compile error, not silently succeed: {generated}"
    );
    assert!(
        !generated.contains("password_digest"),
        "typo must not cause sensitive column to be silently omitted: {generated}"
    );
}

#[test]
fn repository_macro_no_versioned_record_impl_suppresses_generated_impl() {
    // When a model already has a manual VersionedRecord impl, use
    // no_versioned_record_impl to avoid the duplicate-impl (E0119) error.
    let generated = repository_macro(
        quote! { Post, versioned = true, no_versioned_record_impl },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // version_table_name is only emitted inside the impl VersionedRecord for Model
    // block; its absence proves the impl was suppressed.  VersionedRecord itself
    // still appears in the write-path call sites, so we cannot check for that.
    assert!(
        !generated.contains("version_table_name"),
        "no_versioned_record_impl must suppress the generated impl block: {generated}"
    );
    // The write paths and version_history query method must still be present.
    assert!(
        generated.contains("version_history"),
        "version_history query method must still be generated: {generated}"
    );
}

#[test]
fn repository_macro_no_versioned_record_impl_uses_trait_hooks_for_history_writes() {
    // Manual VersionedRecord impls own the values written to history. The
    // generated write paths must call those hooks instead of serializing the
    // model directly, otherwise redaction and normalization are bypassed.
    let generated = repository_macro(
        quote! { Post, versioned = true, no_versioned_record_impl },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("version_column_values"),
        "history writes must call VersionedRecord::version_column_values(): {generated}"
    );
    assert!(
        generated.contains("version_record_id"),
        "history writes must call VersionedRecord::version_record_id(): {generated}"
    );
}

#[test]
fn repository_macro_non_versioned_does_not_emit_versioned_record_impl() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    assert!(
        !generated.contains("VersionedRecord"),
        "non-versioned repository must not generate VersionedRecord impl: {generated}"
    );
}

#[test]
fn repository_macro_non_versioned_does_not_regress() {
    // Repositories that do not opt in must compile and run unchanged.
    // Verify the generated output does not contain any history code.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    // The basic CRUD methods must still be present
    assert!(
        generated.contains("find_by_id"),
        "non-versioned repository must still generate find_by_id"
    );
    assert!(
        generated.contains("save"),
        "non-versioned repository must still generate save"
    );
}

#[test]
fn parse_repo_args_boundary_binds_the_role_and_pins_reads() {
    let tokens: proc_macro2::TokenStream = "Post, boundary = Marketing".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    let boundary = config.boundary.expect("boundary is set");
    assert_eq!(quote! { #boundary }.to_string(), "Marketing");
    assert!(
        config.primary_reads,
        "a replica connects as the owner, so reads stay on the role pool"
    );
}

#[test]
fn parse_repo_args_boundary_defaults_off() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(config.boundary.is_none());
    assert!(!config.primary_reads);
}

#[test]
fn parse_repo_args_boundary_accepts_a_path() {
    let tokens: proc_macro2::TokenStream = "Post, boundary = crate::marketing::Marketing"
        .parse()
        .unwrap();
    assert!(parse_repo_args(tokens).unwrap().boundary.is_some());
}

#[test]
fn parse_repo_args_boundary_with_sharded_is_refused() {
    let tokens: proc_macro2::TokenStream = "Post, boundary = Marketing, sharded".parse().unwrap();
    let Err(err) = parse_repo_args(tokens) else {
        panic!("boundary with sharded must be refused");
    };
    let err = err.to_string();
    assert!(err.contains("boundary") && err.contains("sharded"), "{err}");
}

#[test]
fn repository_with_a_boundary_extracts_the_role_pool() {
    let out = repository_macro(
        quote! { Post, boundary = Marketing },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(out.contains("pool_for :: < Marketing >"), "{out}");
    // Reads stay on the role pool: the route is not read from the state.
    assert!(!out.contains("ReadRoute :: from_state (state)"), "{out}");
}

#[test]
fn repository_without_a_boundary_extracts_the_primary_pool() {
    let out = repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(!out.contains("pool_for"), "{out}");
    // Without `primary_reads`, the read route follows the state (replica).
    assert!(out.contains("ReadRoute :: from_state (state)"), "{out}");
}

#[test]
fn parse_repo_args_boundary_needs_a_type() {
    let tokens: proc_macro2::TokenStream = r#"Post, boundary = "x""#.parse().unwrap();
    assert!(parse_repo_args(tokens).is_err());
}

#[test]
fn parse_repo_args_sharded_flag() {
    let tokens: proc_macro2::TokenStream = "Post, tenant_scoped, sharded".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.model_name.to_string(), "Post");
    assert!(config.sharded, "sharded attribute must be set");
    assert!(config.tenant_scoped, "tenant_scoped must also be set");
}

#[test]
fn parse_repo_args_sharded_defaults_off() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(!config.sharded, "sharded must default to false");
}

#[test]
fn parse_repo_args_sharded_alone() {
    // `sharded` without `tenant_scoped` is allowed — routing uses
    // ShardKeyOverride or the tenancy config.
    let tokens: proc_macro2::TokenStream = "Post, sharded".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(config.sharded);
    assert!(!config.tenant_scoped);
}

// ── §1d: sharded + tenant_scoped across_tenants fan-out ────────

#[test]
fn sharded_tenant_scoped_find_all_contains_fan_out_guard() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // The fan-out guard iterates __shards
    assert!(
        generated.contains("__shards"),
        "sharded+tenant_scoped find_all must contain fan-out guard over __shards: {generated}"
    );
    // It must build a per-shard sub-repo via __autumn_for_shard, which
    // honors that shard's read routing and the parent request context
    // (rather than with_pool_untracked, which forces primary + resets the
    // timeout).
    assert!(
        generated.contains("__autumn_for_shard"),
        "fan-out guard must build sub-repo via __autumn_for_shard: {generated}"
    );
}

#[test]
fn sharded_for_shard_helper_honors_read_route_and_timeout() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // __autumn_for_shard must source pool + read route from the shard and
    // carry the parent's statement timeout / slow threshold.
    assert!(
        generated.contains("fn __autumn_for_shard"),
        "must emit the __autumn_for_shard helper: {generated}"
    );
    assert!(
        generated.contains("__shard . read_route ()") || generated.contains("__shard.read_route()"),
        "sub-repo must adopt the shard's read_route: {generated}"
    );
    assert!(
        generated.contains("__autumn_statement_timeout_ms : self . __autumn_statement_timeout_ms")
            || generated
                .contains("__autumn_statement_timeout_ms: self.__autumn_statement_timeout_ms"),
        "sub-repo must preserve the parent statement timeout: {generated}"
    );
}

/// The connection-acquire helper forks `statement_timeout` per backend
/// (issue #1996, item 4). The Postgres arm sets the session
/// `statement_timeout`; the `SQLite` arm is a deliberate no-op — `SQLite` cannot enforce
/// a per-statement timeout through the async connection wrapper, so autumn-web
/// fail-closes at boot (`db::reject_sqlite_statement_timeout`) whenever a
/// non-zero timeout is configured under the sqlite backend, which guarantees
/// `timeout_ms` is unset or 0 by the time it reaches the `SQLite` arm. This test
/// pins BOTH arms so a future edit cannot (a) drop the Postgres `SET`, or
/// (b) turn the `SQLite` arm into something that silently applies/misuses a
/// real timeout value.
#[test]
fn statement_timeout_forks_per_backend_with_sqlite_noop() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    // The value is threaded to the fork.
    assert!(
        generated.contains("let timeout_ms = self . __autumn_statement_timeout_ms")
            || generated.contains("let timeout_ms = self.__autumn_statement_timeout_ms"),
        "must read the threaded statement timeout: {generated}"
    );

    // Postgres arm: the shared helper sends the session `SET` ahead of the
    // method's first statement, without a round trip.
    assert!(
        generated.contains(
            "pg => { { :: autumn_web :: __private :: set_session_timeout \
             (& mut * conn , timeout_ms)"
        ),
        "pg arm must set the session timeout: {generated}"
    );

    // SQLite arm: an explicit `let _ = timeout_ms ;` no-op — NOT a
    // `SET statement_timeout`, NOT any other application of the value. The
    // boot guard (asserted by the runtime test
    // `sqlite_statement_timeout_fail_closed`) makes this no-op correct rather
    // than a silent swallow of a configured guarantee.
    let sqlite_arm_start = generated
        .find("sqlite => { { let _ = timeout_ms ;")
        .or_else(|| generated.find("sqlite => {{ let _ = timeout_ms ;"));
    assert!(
        sqlite_arm_start.is_some(),
        "sqlite arm must be the deliberate `let _ = timeout_ms;` no-op backed by \
         the boot guard: {generated}"
    );

    // The two arms live inside one `backend_select!` seam.
    assert!(
        generated.contains("backend_select ! { pg => { {"),
        "the fork must be a backend_select! seam: {generated}"
    );
}

#[test]
fn sharded_tenant_scoped_find_by_id_fans_out() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("__autumn_find_by_id_one_shard"),
        "sharded+tenant_scoped find_by_id must fan out via a one-shard helper: {generated}"
    );
}

#[test]
fn sharded_tenant_scoped_derived_read_fans_out() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! {
            pub trait PostRepository {
                async fn find_by_title(&self, title: String) -> Vec<Post>;
            }
        },
    )
    .to_string();

    // A derived read fans out via a generated one-shard helper rather than
    // hitting only the originally-routed shard.
    assert!(
        generated.contains("__autumn_find_by_title_one_shard"),
        "derived read must fan out via a one-shard helper: {generated}"
    );
}

#[test]
fn sharded_tenant_scoped_derived_read_with_borrowed_param_rejects() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! {
            pub trait PostRepository {
                async fn find_by_title(&self, title: &str) -> Vec<Post>;
            }
        },
    )
    .to_string();

    // A borrowed param can't be cloned into an owned 'static value for the
    // fan-out futures, so it must reject cross-shard rather than emit a
    // one-shard helper (which would not compile).
    assert!(
        !generated.contains("__autumn_find_by_title_one_shard"),
        "borrowed-param derived read must not fan out: {generated}"
    );
    assert!(
        generated.contains("cross-shard find_by_title is not supported"),
        "borrowed-param derived read must reject cross-shard: {generated}"
    );
}

#[test]
fn sharded_tenant_scoped_derived_write_rejects_cross_shard() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! {
            pub trait PostRepository {
                async fn delete_by_title(&self, title: String);
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("cross-shard derived writes are not supported"),
        "derived write on a sharded across_tenants repo must reject: {generated}"
    );
}

#[test]
fn sharded_fan_out_calls_inherent_one_shard_helpers_not_trait_methods() {
    // Regression: the fan-out must route through inherent
    // `__autumn_*_one_shard` helpers rather than recursively calling the
    // RPITIT trait methods, or the read futures' `Send` auto-trait becomes
    // unprovable once hooks/versioning add captured state (issue #1209 §1d).
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded, versioned = true, hooks = PostHooks },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    for helper in [
        "__autumn_find_all_one_shard",
        "__autumn_count_one_shard",
        "__autumn_exists_by_id_one_shard",
    ] {
        assert!(
            generated.contains(helper),
            "fan-out must define and call the inherent helper {helper}: {generated}"
        );
    }
}

#[test]
fn versioned_tenant_scoped_delete_many_chunk_is_a_block_expression() {
    // Regression: the chunked delete in the versioned path is assigned with
    // `let chunk_deleted_ids = <expr>`, so the tenant-scoped
    // `delete_returning_expr` must be a braced block — otherwise it emits
    // `let chunk_deleted_ids = let query = ...` (issue #1209 §1e).
    let generated = repository_macro(
        quote! { Post, tenant_scoped, versioned = true, hooks = PostHooks },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("let chunk_deleted_ids = {"),
        "versioned+tenant_scoped delete_many must wrap the chunk expression in a block: {generated}"
    );
    assert!(
        !generated.contains("let chunk_deleted_ids = let "),
        "versioned+tenant_scoped delete_many must not emit `let x = let y` : {generated}"
    );
}

#[test]
fn sharded_tenant_scoped_count_contains_fan_out_guard() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let count_pos = generated
        .find("async fn count")
        .expect("count must be generated");
    let section = &generated[count_pos..count_pos + 600];
    assert!(
        section.contains("__shards"),
        "sharded+tenant_scoped count must fan out across shards: {section}"
    );
}

#[test]
fn sharded_tenant_scoped_exists_by_id_contains_fan_out_guard() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let pos = generated
        .find("async fn exists_by_id")
        .expect("exists_by_id must be generated");
    let section = &generated[pos..pos + 800];
    assert!(
        section.contains("__shards"),
        "sharded+tenant_scoped exists_by_id must fan out across shards: {section}"
    );
}

#[test]
fn sharded_tenant_scoped_write_methods_have_cross_shard_guard() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // The error message for cross-shard writes must appear in generated code
    assert!(
        generated.contains("cross-shard writes are not supported"),
        "sharded+tenant_scoped write methods must include cross-shard write guard: {generated}"
    );
}

#[test]
fn sharded_tenant_scoped_page_has_cross_shard_guard() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let page_pos = generated
        .find("async fn page")
        .expect("page must be generated");
    let section = &generated[page_pos..page_pos + 600];
    assert!(
        section.contains("cross-shard pagination is not supported"),
        "sharded+tenant_scoped page() must include cross-shard pagination guard: {section}"
    );
}

#[test]
fn non_sharded_tenant_scoped_has_no_fan_out_guard() {
    // Non-sharded repos must NOT have the shard fan-out code
    let generated = repository_macro(
        quote! { Post, tenant_scoped },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        !generated.contains("cross-shard writes are not supported"),
        "non-sharded repo must not contain cross-shard write guard: {generated}"
    );
    assert!(
        !generated.contains("cross-shard pagination is not supported"),
        "non-sharded repo must not contain cross-shard pagination guard: {generated}"
    );
}

// ── §1d: cross-shard soft-delete / search / version_history / preload ──

#[test]
fn sharded_tenant_scoped_soft_delete_readers_fan_out_and_reject() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // with_deleted / only_deleted fan out via inherent one-shard helpers.
    assert!(
        generated.contains("__autumn_with_deleted_one_shard"),
        "with_deleted must fan out via a one-shard helper: {generated}"
    );
    assert!(
        generated.contains("__autumn_only_deleted_one_shard"),
        "only_deleted must fan out via a one-shard helper: {generated}"
    );
    // page_only_deleted is paginated and must reject cross-shard.
    assert!(
        generated.contains("cross-shard page_only_deleted is not supported"),
        "page_only_deleted must reject cross-shard: {generated}"
    );
}

#[test]
fn sharded_tenant_scoped_search_fans_out_and_search_page_rejects() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded, searchable },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // search (Vec-returning) fans out via an inherent one-shard helper.
    assert!(
        generated.contains("__autumn_search_one_shard"),
        "search must fan out via a one-shard helper: {generated}"
    );
    // search_page is paginated and must reject cross-shard.
    assert!(
        generated.contains("cross-shard search_page is not supported"),
        "search_page must reject cross-shard: {generated}"
    );
}

#[test]
fn sharded_tenant_scoped_version_history_rejects_cross_shard() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // version_history is keyed by a single (per-shard ambiguous) record_id
    // and is paginated, so it rejects rather than fanning out.
    assert!(
        generated.contains("cross-shard version_history is not supported"),
        "version_history must reject cross-shard: {generated}"
    );
}

#[test]
fn sharded_tenant_scoped_preload_rejects_cross_shard() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // preload cannot load associations from a single routed connection
    // across shards, so it rejects cross-shard.
    assert!(
        generated.contains("cross-shard preload is not supported"),
        "preload must reject cross-shard: {generated}"
    );
}

#[test]
fn non_sharded_soft_delete_readers_have_no_fan_out() {
    // Non-sharded soft_delete repos keep the plain readers (no helpers,
    // no reject messages).
    let generated = repository_macro(
        quote! { Post, tenant_scoped, soft_delete },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        !generated.contains("__autumn_with_deleted_one_shard"),
        "non-sharded with_deleted must not emit a one-shard helper: {generated}"
    );
    assert!(
        !generated.contains("cross-shard page_only_deleted is not supported"),
        "non-sharded page_only_deleted must not reject cross-shard: {generated}"
    );
}

#[test]
fn sharded_without_tenant_scoped_has_no_write_guard() {
    // `sharded` alone (no `tenant_scoped`) means no across_tenants(), so
    // the write guard is also not generated.
    let generated = repository_macro(
        quote! { Post, sharded },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        !generated.contains("cross-shard writes are not supported"),
        "sharded-only repo must not contain cross-shard write guard: {generated}"
    );
}

// ── #1342: declarative retention sweeps ─────────────────────────────

#[cfg(feature = "retention")]
#[test]
fn retention_age_based_parses_after_and_basis() {
    let tokens: proc_macro2::TokenStream = "Post, retention(after = \"30d\", basis = created_at)"
        .parse()
        .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    let retention = config.retention.expect("retention should be parsed");
    assert_eq!(retention.after.as_deref(), Some("30d"));
    assert_eq!(
        retention.basis.as_ref().map(ToString::to_string).as_deref(),
        Some("created_at")
    );
    assert!(retention.purge_deleted_after.is_none());
}

#[cfg(feature = "retention")]
#[test]
fn retention_purge_deleted_after_requires_soft_delete() {
    let tokens: proc_macro2::TokenStream = "Post, retention(purge_deleted_after = \"90d\")"
        .parse()
        .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("purge_deleted_after without soft_delete must be rejected");
    };
    assert!(
        error.to_string().contains("soft_delete"),
        "purge_deleted_after without soft_delete must error mentioning soft_delete: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_purge_deleted_after_with_soft_delete_parses() {
    let tokens: proc_macro2::TokenStream =
        "Post, soft_delete, retention(purge_deleted_after = \"90d\")"
            .parse()
            .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    let retention = config.retention.expect("retention should be parsed");
    assert_eq!(retention.purge_deleted_after.as_deref(), Some("90d"));
}

#[cfg(feature = "retention")]
#[test]
fn retention_after_requires_basis() {
    let tokens: proc_macro2::TokenStream = "Post, retention(after = \"30d\")".parse().unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("after without basis must be rejected");
    };
    assert!(
        error.to_string().contains("basis"),
        "after without basis must error mentioning basis: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_requires_after_or_purge_deleted_after() {
    // Empty `retention()` is a syn nested-meta-list parse error (there is
    // nothing to iterate), not our own validation — still a compile
    // error pointing at the empty parens, just not our custom wording.
    let tokens: proc_macro2::TokenStream = "Post, retention()".parse().unwrap();
    assert!(
        parse_repo_args(tokens).is_err(),
        "empty retention(...) must be rejected"
    );

    // `retention(batch_size = 10)` alone (no after/purge_deleted_after)
    // reaches our own validation and must name both real options.
    let tokens: proc_macro2::TokenStream = "Post, retention(batch_size = 10)".parse().unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("retention(...) with no after/purge_deleted_after must be rejected");
    };
    assert!(
        error.to_string().contains("after") && error.to_string().contains("purge_deleted_after"),
        "retention(...) missing both options must error naming both: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_duplicate_after() {
    // Regression (#1342 review round 21, P1): a repeated key used to
    // silently keep the LAST value with no error —
    // retention(after = "90d", after = "7d", basis = created_at) would
    // compile and hard-delete rows after 7 days, not the presumably
    // intended 90. Since retention(...) controls irreversible
    // deletion, this must fail loudly instead.
    let tokens: proc_macro2::TokenStream =
        "Post, retention(after = \"90d\", after = \"7d\", basis = created_at)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("duplicate `after = ...` must be rejected");
    };
    assert!(
        error.to_string().contains("duplicate") && error.to_string().contains("after"),
        "the error must mention the duplicate `after` key: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_duplicate_basis() {
    let tokens: proc_macro2::TokenStream =
        "Post, retention(after = \"30d\", basis = created_at, basis = updated_at)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("duplicate `basis = ...` must be rejected");
    };
    assert!(
        error.to_string().contains("duplicate") && error.to_string().contains("basis"),
        "the error must mention the duplicate `basis` key: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_duplicate_purge_deleted_after() {
    let tokens: proc_macro2::TokenStream = "Post, soft_delete, \
         retention(purge_deleted_after = \"90d\", purge_deleted_after = \"7d\")"
        .parse()
        .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("duplicate `purge_deleted_after = ...` must be rejected");
    };
    assert!(
        error.to_string().contains("duplicate")
            && error.to_string().contains("purge_deleted_after"),
        "the error must mention the duplicate `purge_deleted_after` key: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_duplicate_batch_size() {
    let tokens: proc_macro2::TokenStream = "Post, \
         retention(after = \"30d\", basis = created_at, batch_size = 10, batch_size = 20)"
        .parse()
        .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("duplicate `batch_size = ...` must be rejected");
    };
    assert!(
        error.to_string().contains("duplicate") && error.to_string().contains("batch_size"),
        "the error must mention the duplicate `batch_size` key: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_duplicate_every() {
    let tokens: proc_macro2::TokenStream = "Post, \
         retention(after = \"30d\", basis = created_at, every = \"1h\", every = \"5m\")"
        .parse()
        .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("duplicate `every = ...` must be rejected");
    };
    assert!(
        error.to_string().contains("duplicate") && error.to_string().contains("every"),
        "the error must mention the duplicate `every` key: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_repeated_retention_clause() {
    // Regression (#1342 review round 22, P1): round 21 caught a
    // repeated KEY within one retention(...) clause, but repeating the
    // ENTIRE clause still silently overwrote the first policy with the
    // second, no error — e.g. retention(after = "90d", basis =
    // created_at), retention(after = "7d", basis = created_at) would
    // compile with the seven-day policy despite declaring 90 days
    // first. Since retention(...) controls irreversible deletion, this
    // must fail loudly too.
    let tokens: proc_macro2::TokenStream = "Post, \
         retention(after = \"90d\", basis = created_at), \
         retention(after = \"7d\", basis = created_at)"
        .parse()
        .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("a repeated retention(...) clause must be rejected");
    };
    assert!(
        error.to_string().contains("duplicate") && error.to_string().contains("retention"),
        "the error must mention the duplicate retention(...) clause: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_sharded() {
    let tokens: proc_macro2::TokenStream =
        "Post, sharded, retention(after = \"30d\", basis = created_at)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("retention + sharded must be rejected");
    };
    assert!(
        error.to_string().contains("sharded"),
        "retention + sharded must be rejected: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_versioned() {
    // Regression (#1342 review round 4): the sweep mutates rows
    // directly and does not run the version-history-writing delete
    // path delete_by_id/delete_many use, so a swept row would vanish
    // with no audit record. Reject rather than silently drop history.
    let tokens: proc_macro2::TokenStream =
        "Post, versioned = true, retention(after = \"30d\", basis = created_at)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("retention + versioned = true must be rejected");
    };
    assert!(
        error.to_string().contains("versioned"),
        "retention + versioned = true must be rejected: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_hooks() {
    // Regression (#1342 review round 5): the sweep mutates rows
    // directly and does not run the hook-aware delete path
    // delete_by_id/delete_many use, so a before_delete hook that
    // rejects deletion (e.g. a published-record guard) cannot protect
    // a row from the scheduled sweep, and post-delete side effects
    // never run. Reject rather than silently skip hooks.
    let tokens: proc_macro2::TokenStream =
        "Post, hooks = PostHooks, retention(after = \"30d\", basis = created_at)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("retention + hooks = Type must be rejected");
    };
    assert!(
        error.to_string().contains("hooks"),
        "retention + hooks = Type must be rejected: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_broadcasts() {
    // Regression (#1342 review round 9): the scaffolded-live broadcast
    // hook (`broadcasts = true` without an explicit hooks type) is
    // installed later in repository_macro, past the point where the
    // retention validation block runs — so `hooks_type.is_some()` alone
    // doesn't see it. The sweep still mutates rows directly and skips
    // the inline delete broadcast, leaving realtime subscribers with a
    // stale record after a sweep. Reject the combination explicitly.
    let tokens: proc_macro2::TokenStream =
        "Post, broadcasts = true, retention(after = \"30d\", basis = created_at)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("retention + broadcasts = true must be rejected");
    };
    assert!(
        error.to_string().contains("broadcasts"),
        "retention + broadcasts = true must be rejected: {error}"
    );
}

#[cfg(all(feature = "retention", feature = "position"))]
#[test]
fn retention_rejects_position() {
    // #2240: the sweep batches many rows into one DELETE/UPDATE statement.
    // A position-scoped table's per-row compaction trigger only sees its
    // own pre-statement OLD position, so sweeping several live rows from
    // the same scope in one statement can leave a gap (same root cause
    // already fixed for delete_many/update_many). Reject rather than
    // silently corrupt the ordered sequence.
    let tokens: proc_macro2::TokenStream =
        "Post, position, retention(after = \"30d\", basis = created_at)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("retention + position(...) must be rejected");
    };
    assert!(
        error.to_string().contains("position"),
        "retention + position(...) must be rejected: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_dependent() {
    // Regression (#1342 review): the sweep mutates rows directly and
    // does not run the cascade-aware delete path dependent(...)
    // generates, so it must be rejected rather than silently orphaning
    // (or leaving active) children.
    let tokens: proc_macro2::TokenStream =
        "Post, dependent(PgCommentRepository, fk = \"post_id\", on_delete = destroy), \
         retention(after = \"30d\", basis = created_at)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("retention + dependent(...) must be rejected");
    };
    assert!(
        error.to_string().contains("dependent"),
        "retention + dependent(...) must be rejected: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_accepts_batch_size_and_every() {
    let tokens: proc_macro2::TokenStream =
        "Post, retention(after = \"30d\", basis = created_at, batch_size = 250, every = \"15m\")"
            .parse()
            .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    let retention = config.retention.expect("retention should be parsed");
    assert_eq!(retention.batch_size, Some(250));
    assert_eq!(retention.every.as_deref(), Some("15m"));
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_zero_batch_size() {
    // batch_size = 0 would SELECT ... LIMIT 0 every run forever: the
    // sweep reports success with rows_swept = 0 and never deletes
    // anything, with no error signal (issue #1342 review finding).
    let tokens: proc_macro2::TokenStream =
        "Post, retention(after = \"30d\", basis = created_at, batch_size = 0)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("batch_size = 0 must be rejected");
    };
    assert!(
        error.to_string().contains("batch_size"),
        "batch_size = 0 must error mentioning batch_size: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_deleted_at_as_soft_delete_age_basis() {
    // Regression (#1342 review round 17): on a soft_delete repository,
    // the age branch's query always combines `basis < cutoff` with the
    // generated `deleted_at IS NULL` filter. If `basis = deleted_at`,
    // SQL's NULL semantics mean no live row (deleted_at IS NULL) can
    // ever also satisfy `deleted_at < cutoff` — the age sweep silently
    // sweeps nothing forever, with no error signal.
    let tokens: proc_macro2::TokenStream =
        "Post, soft_delete, retention(after = \"30d\", basis = deleted_at)"
            .parse()
            .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("basis = deleted_at on a soft_delete repository must be rejected");
    };
    assert!(
        error.to_string().contains("deleted_at"),
        "the error must mention deleted_at: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_accepts_deleted_at_basis_without_soft_delete() {
    // `basis = deleted_at` is only a trap on a soft_delete repository —
    // without soft_delete there is no generated `deleted_at IS NULL`
    // filter to collide with, and a plain hard-delete table happening
    // to have its own `deleted_at` column (e.g. from an external
    // system) is a legitimate age basis.
    let tokens: proc_macro2::TokenStream = "Post, retention(after = \"30d\", basis = deleted_at)"
        .parse()
        .unwrap();
    assert!(
        parse_repo_args(tokens).is_ok(),
        "basis = deleted_at without soft_delete must be accepted"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_rejects_batch_size_too_large() {
    // Regression (#1342 review round 2): batch_size must fit in a
    // Postgres LIMIT (i64). A value above i64::MAX would wrap to a
    // negative LIMIT and every sweep query would fail at runtime, with
    // no signal until the first scheduled tick.
    let tokens: proc_macro2::TokenStream = format!(
        "Post, retention(after = \"30d\", basis = created_at, batch_size = {})",
        i64::MAX as u64 + 1
    )
    .parse()
    .unwrap();
    let Err(error) = parse_repo_args(tokens) else {
        panic!("batch_size > i64::MAX must be rejected");
    };
    assert!(
        error.to_string().contains("batch_size"),
        "batch_size > i64::MAX must error mentioning batch_size: {error}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn retention_accepts_batch_size_at_i64_max() {
    let tokens: proc_macro2::TokenStream = format!(
        "Post, retention(after = \"30d\", basis = created_at, batch_size = {})",
        i64::MAX as u64
    )
    .parse()
    .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(
        config
            .retention
            .expect("retention should be parsed")
            .batch_size,
        Some(i64::MAX as u64)
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_task_name_is_table_qualified_not_model_qualified() {
    // Regression (#1342 review round 2): two models named the same in
    // different modules would collide on a model-derived task name.
    // Table names are schema-unique, so the sweep task name must be
    // derived from `table`, not from the model identifier.
    let generated = repository_macro(
        quote! { Post, table = "custom_posts_table", retention(after = "30d", basis = created_at) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("retention-sweep-custom_posts_table"),
        "task name must be derived from the table name, not the model name: {generated}"
    );
    assert!(
        !generated.contains("retention-sweep-post\""),
        "task name must not be derived from the model name: {generated}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_task_name_preserves_table_case() {
    // Regression (#1342 review round 6): Postgres allows distinct
    // quoted tables that differ only in case ("Events" vs "events").
    // Lowercasing the table name for the task name would collide them
    // on one coordination lock — the exact bug the table-qualified
    // task name was introduced to prevent. The table name must be used
    // verbatim.
    let generated = repository_macro(
        quote! { Post, table = "Events", retention(after = "30d", basis = created_at) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("retention-sweep-Events"),
        "task name must preserve the table name's original case: {generated}"
    );
    assert!(
        !generated.contains("retention-sweep-events"),
        "task name must not be lowercased: {generated}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_uses_boxed_query_with_optional_cursor() {
    // Regression (#1342 review round 2): the sweep must page with an
    // Option<i64> cursor (None on the first page, Some(id) afterward)
    // rather than a sentinel floor like i64::MIN, which would silently
    // exclude a row whose id is exactly i64::MIN. into_boxed() is what
    // lets the cursor filter be applied conditionally.
    let generated = repository_macro(
        quote! { Post, retention(after = "30d", basis = created_at) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("into_boxed"),
        "sweep query must use into_boxed() to conditionally apply the cursor filter: {generated}"
    );
    assert!(
        !generated.contains("i64 :: MIN"),
        "sweep must not use an i64::MIN sentinel cursor: {generated}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_maintains_counter_cache_before_mutating() {
    // A counter-cached model swept by `retention(...)` must move its parent's
    // counter, mirroring `delete_many`'s `cc_before_delete_chunk`. Every mutation
    // site — the age branch's soft-delete UPDATE and the purge branch's hard
    // DELETE — must call `counter_cache_before_delete_many` before applying the
    // mutation. Scoped to the retention_run section via `generated_fn`, the helper
    // the #1325 counter-cache tests use, so this does not just count the base CRUD
    // trait's unrelated `delete_many` occurrences of the same name (#1342).
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let retention_run = generated_fn(&generated, "async fn __autumn_retention_run");
    assert_eq!(
        retention_run
            .matches("counter_cache_before_delete_many")
            .count(),
        // Three call sites, not two: the age branch's mutation is
        // spliced into both the primary pass and the round-13 reclaim
        // pass (which shares the same apply_stmt fragment), plus the
        // purge branch's own single call site.
        3,
        "the age branch's primary pass, its round-13 reclaim pass, and the purge \
         (hard-delete) branch must all call counter_cache_before_delete_many: \
         {retention_run}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_counter_cache_uses_immediate_transaction() {
    // On SQLite, `maybe_for_update!` degrades to a plain read, so a deferred
    // `scoped_transaction` would not take a write lock until the first write,
    // leaving a window for a concurrent writer to commit between the locked-ids
    // SELECT and that write — which SQLite reports as `SQLITE_BUSY_SNAPSHOT`
    // rather than waiting on the busy timeout. Every counter-cache sweep
    // transaction must use `scoped_immediate_transaction` instead, matching every
    // other generated read-then-write mutation path (#1342).
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let retention_run = generated_fn(&generated, "async fn __autumn_retention_run");
    assert_eq!(
        retention_run
            .matches("scoped_immediate_transaction")
            .count(),
        // Three call sites, not two: the age branch's mutation is
        // spliced into both the primary pass and the round-13 reclaim
        // pass (which shares the same apply_stmt fragment), plus the
        // purge branch's own single call site.
        3,
        "the age branch's primary pass, its round-13 reclaim pass, and the purge \
         (hard-delete) branch must all use scoped_immediate_transaction: {retention_run}"
    );
    assert!(
        !retention_run.contains("scoped_transaction ::"),
        "counter-cache sweep transactions must not use the deferred \
         scoped_transaction: {retention_run}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_counter_cache_locks_ordered_by_id() {
    // On Postgres a counter-cached sweep's `FOR UPDATE` lock query raced a
    // concurrent `delete_many` locking an overlapping batch of the same children.
    // `delete_many`'s own `counter_cache_before_delete_many` locks ascending by id
    // to avoid a deadlock, but that only helps if every locker does the same:
    // without an explicit `order()` here too, the two transactions could take the
    // same rows in opposite orders and one would be aborted. Applies to all three
    // mutation sites — age soft-delete, age hard-delete, purge hard-delete (#1342).
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let retention_run = generated_fn(&generated, "async fn __autumn_retention_run");

    // Distinguishes the FOR UPDATE lock queries from the unrelated
    // (and already-ordered) batch-select queries: the lock queries end
    // `.select(id))` — the extra `)` closing `maybe_for_update!(...)`
    // — immediately followed by `.load`, whereas the batch-select
    // queries continue with `.limit(...)` first.
    assert_eq!(
        retention_run
            .matches("id . asc ()) . select (posts :: id)) . load")
            .count(),
        3,
        "each of the three FOR UPDATE lock queries (age primary pass, age reclaim pass, \
         purge) must order by id ascending before locking: {retention_run}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_mutations_serialize_self_reference_before_any_row_lock() {
    // A counter-cache hook takes the per-table advisory lock that serializes
    // mutations on a self-referential table, but the delete family row-locks
    // before its hook runs: the hooked delete loads the row `FOR UPDATE` for
    // `before_delete`, `delete_many` preloads its rows, and a retention sweep
    // locks its batch. Each of those transactions therefore takes the lock
    // first, or two of them holding each other's parent row deadlock on the
    // way to it (Codex review, PR #2632).
    let serialize = "counter_cache_serialize_self_referential";

    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let retention_run = generated_fn(&generated, "async fn __autumn_retention_run");
    let mut rest = retention_run;
    let mut locks = 0;
    while let Some(lock) = rest.find("let __locked_ids") {
        let taken = rest[..lock]
            .rfind(serialize)
            .expect("every retention lock query is preceded by the serialization lock");
        assert!(
            !rest[taken..lock].contains("maybe_for_update !"),
            "the serialization lock must come before the batch lock, not after: {retention_run}"
        );
        rest = &rest[lock + "let __locked_ids".len()..];
        locks += 1;
    }
    assert_eq!(locks, 3, "three retention lock sites: {retention_run}");

    // The hooked delete loads the row `FOR UPDATE` for `before_delete`, and
    // the hooked `delete_many` preloads its rows the same way.
    let hooked = durable_hook_repository_tokens();
    for signature in ["async fn delete_by_id", "async fn delete_many"] {
        let body = generated_fn(&hooked, signature);
        let taken = body
            .find(serialize)
            .unwrap_or_else(|| panic!("{signature} takes the serialization lock: {body}"));
        let lock = body
            .find("maybe_for_update !")
            .unwrap_or_else(|| panic!("{signature} row-locks: {body}"));
        assert!(
            taken < lock,
            "{signature} must take the serialization lock before its first row lock: {body}"
        );
    }
    // An inserted row is locked to a foreign-key check from the moment it
    // is inserted, so a save takes the lock before its insert, with and
    // without hooks.
    let plain =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    for (label, generated) in [("hooked", &hooked), ("plain", &plain)] {
        for signature in ["async fn save (", "async fn save_many ("] {
            let body = generated_fn(generated, signature);
            let taken = body.find(serialize).unwrap_or_else(|| {
                panic!("{label} {signature} takes the serialization lock: {body}")
            });
            let insert = body
                .find("insert_into")
                .unwrap_or_else(|| panic!("{label} {signature} inserts: {body}"));
            assert!(
                taken < insert,
                "{label} {signature} must take the serialization lock before its insert: {body}"
            );
        }
    }
}

#[test]
fn repository_without_retention_has_no_retention_spec() {
    let tokens: proc_macro2::TokenStream = "Post".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(config.retention.is_none());
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_report_carries_table_identity() {
    // Regression (#1342 review round 5): descriptor filtering was
    // disambiguated by table (round 4), but the generated report still
    // only carried `model` — an unfiltered dry run on two same-named
    // models would print indistinguishable rows and merge their
    // metrics. The report (and the metrics label) must carry `table`
    // too.
    let generated = repository_macro(
        quote! { Post, table = "custom_posts_table", retention(after = "30d", basis = created_at) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("table : \"custom_posts_table\" . to_string ()"),
        "generated RetentionSweepReport must carry the table name: {generated}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_generates_sweep_and_task_info() {
    let generated = repository_macro(
        quote! { Post, retention(after = "30d", basis = created_at) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("__autumn_retention_sweep"),
        "retention(...) must generate a sweep method: {generated}"
    );
    assert!(
        generated.contains("__autumn_retention_dry_run"),
        "retention(...) must generate a dry-run method: {generated}"
    );
    assert!(
        generated.contains("RetentionSweepDescriptor"),
        "retention(...) must register an inventory descriptor: {generated}"
    );
    assert!(
        generated.contains("TaskCoordination :: Fleet"),
        "retention sweeps must use fleet coordination for multi-replica safety: {generated}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_validates_after_duration_inside_task_info_builder() {
    // Regression (#1342 review): `after`/`purge_deleted_after` must be
    // validated eagerly at task-registration time (inside
    // __autumn_retention_task_info, which collect_retention_tasks()
    // calls at boot) — matching `every` — rather than lazily inside
    // __autumn_retention_run, where a typo'd duration would only panic
    // on the sweep's first scheduled tick.
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let task_info_start = generated
        .find("fn __autumn_retention_task_info")
        .expect("task_info builder present");
    let task_info_region =
        &generated[task_info_start..(task_info_start + 5000).min(generated.len())];

    assert!(
        task_info_region.matches("parse_duration").count() >= 3,
        "task_info builder must validate `after`, `purge_deleted_after`, AND `every` \
         up front (three parse_duration calls): {task_info_region}"
    );
    assert!(
        task_info_region.contains("\"30d\""),
        "task_info builder must validate the `after` duration string: {task_info_region}"
    );
    assert!(
        task_info_region.contains("\"90d\""),
        "task_info builder must validate the `purge_deleted_after` duration string: {task_info_region}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_validates_signed_duration_range_at_boot() {
    // Regression (#1342 review round 15): `parse_duration` only
    // validates that a duration string parses to a `std::time::Duration`
    // — a value that parses fine there (e.g. a huge second count like
    // "18446744073709551615s") can still overflow `SignedDuration`'s
    // range, which the sweep loop converts to in order to compute the
    // cutoff. Before this fix, that class of error only panicked on the
    // sweep's first scheduled tick; the task_info builder must also run
    // the `SignedDuration::try_from` conversion up front.
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let task_info_start = generated
        .find("fn __autumn_retention_task_info")
        .expect("task_info builder present");
    let task_info_region =
        &generated[task_info_start..(task_info_start + 5000).min(generated.len())];

    assert!(
        task_info_region
            .matches("SignedDuration :: try_from")
            .count()
            >= 2,
        "task_info builder must validate both `after` and `purge_deleted_after` convert to \
         a SignedDuration up front (two try_from calls): {task_info_region}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_validates_cutoff_arithmetic_at_boot() {
    // Regression (#1342 review round 16): fitting `SignedDuration`'s
    // range (round 15's fix) doesn't mean subtracting it from a clock
    // reading stays inside `civil::DateTime`'s representable range — e.g.
    // `after = "100000000d"` (~274,000 years) still panics the sweep's
    // first scheduled tick at `now - duration`. The task_info builder
    // must also perform the checked cutoff subtraction against the real
    // wall clock up front, for both `after` and `purge_deleted_after`.
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let task_info_start = generated
        .find("fn __autumn_retention_task_info")
        .expect("task_info builder present");
    let task_info_region =
        &generated[task_info_start..(task_info_start + 5000).min(generated.len())];

    assert!(
        task_info_region.matches("checked_sub (").count() >= 2,
        "task_info builder must validate checked cutoff arithmetic for both `after` and \
         `purge_deleted_after` up front: {task_info_region}"
    );
    assert!(
        task_info_region.contains("time :: ambient_now"),
        "boot-time cutoff validation must use the ambient clock (the real wall clock \
         outside a `Sim`), since task_info() has no state/ClockSource parameter \
         (#2967): {task_info_region}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_runtime_cutoff_uses_checked_subtraction() {
    // Regression (#1342 review round 16): the sweep loop computed the
    // cutoff with plain `-`, which panics on overflow. A boot-validated
    // duration doesn't guarantee this stays safe against every possible
    // clock reading (e.g. a custom/test clock near civil::DateTime::MIN),
    // so the runtime computation must also use checked subtraction, not
    // just boot-time validation against the wall clock.
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let retention_run = generated_fn(&generated, "async fn __autumn_retention_run");

    assert!(
        retention_run.matches("checked_sub (").count() >= 2,
        "the age and purge branches must both compute their cutoff with checked \
         subtraction, not plain `-`: {retention_run}"
    );
    assert!(
        !retention_run.contains("- __age_span") && !retention_run.contains("- __purge_span"),
        "the runtime cutoff computation must not use plain `-`, which panics on overflow: \
         {retention_run}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_logs_partial_sweep_before_propagating_error() {
    // Regression (#1342 review round 16): each batch commits
    // independently (no transaction spans the whole run), so a mid-run
    // failure still leaves earlier batches' mutations committed. Before
    // this fix, a bare `?` inside the age/purge loops returned straight
    // out of __autumn_retention_run, skipping the report construction
    // entirely — so log_retention_sweep (which bumps
    // retention_sweep_rows_total) never saw the partial rows_swept, and
    // no structured report recorded the partial work.
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let retention_run = generated_fn(&generated, "async fn __autumn_retention_run");

    assert!(
        retention_run.contains("__sweep_result"),
        "the sweep's Result must be captured rather than propagated with a bare `?`, so \
         partial progress can still be logged: {retention_run}"
    );
    assert!(
        retention_run.contains("log_retention_sweep (& report)"),
        "the error path must call log_retention_sweep with the partial report before \
         propagating: {retention_run}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_rejects_model_declared_dependents_at_boot() {
    // `parse_repo_args`'s `dependents.is_empty()` check sees only
    // repository-attribute `dependent(...)`. It cannot see a model-declared
    // `#[has_many(..., dependent = ...)]` or `#[has_one(...)]`, resolved only at
    // runtime via `Model::dependents()` from the separate `#[model]` invocation.
    // The generated `task_info` builder must assert that runtime slice is empty at
    // boot, for the same reason the compile-time rejection exists: the sweep
    // mutates rows directly and never drives the cascade-aware delete path
    // `Model::dependents()` feeds (#1342).
    let generated = repository_macro(
        quote! { Post, retention(after = "30d", basis = created_at) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let task_info_start = generated
        .find("fn __autumn_retention_task_info")
        .expect("task_info builder present");
    let task_info_region =
        &generated[task_info_start..(task_info_start + 4000).min(generated.len())];

    assert!(
        task_info_region.contains("AutumnDependents") && task_info_region.contains("dependents"),
        "task_info builder must assert Model::dependents() is empty at boot: {task_info_region}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_rejects_oversized_batch_for_bind_limit_at_boot() {
    // Regression (#1342 review round 11): parse_repo_args only rejects
    // batch_size values that overflow i64 (the Postgres LIMIT bound).
    // Whether SQLite's much lower MAX_BIND_PARAMS (32766) applies
    // depends on the *consuming* crate's active backend feature, which
    // this proc macro can't see — so the check has to be a boot-time
    // assert against `autumn_web::repository::MAX_BIND_PARAMS` (a
    // per-backend const resolved in the consuming crate), not a
    // compile-time syn::Error here.
    let generated = repository_macro(
        quote! { Post, retention(after = "30d", basis = created_at, batch_size = 50000) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let task_info_start = generated
        .find("fn __autumn_retention_task_info")
        .expect("task_info builder present");
    let task_info_region =
        &generated[task_info_start..(task_info_start + 4000).min(generated.len())];

    assert!(
        task_info_region.contains("MAX_BIND_PARAMS") && task_info_region.contains("50000"),
        "task_info builder must assert batch_size fits under MAX_BIND_PARAMS at boot: \
         {task_info_region}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_purge_borrows_unused_age_batch_capacity() {
    // Regression (#1342 review round 11): a fixed 50/50 split between
    // the age and purge phases wasted budget whenever one phase's
    // backlog was small — e.g. one stale live row plus a 600-batch
    // purge backlog used to cap purge at exactly half the budget even
    // though the age phase left hundreds of batches unused. The purge
    // phase's cap must now be computed at runtime as the total budget
    // minus however many batches the age phase actually used, not a
    // macro-time literal half-share.
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("saturating_sub (__age_batches)"),
        "purge phase must borrow the age phase's unused batch capacity at runtime: \
         {generated}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_retention_age_reclaims_unused_purge_batch_capacity() {
    // Round 11 let only the purge phase borrow the age phase's unused capacity.
    // The reverse — a large age backlog with a small or empty purge backlog — was
    // still capped at a fixed half-budget for age, with no way to reclaim what
    // purge left unused. Age's reclaim pass must be generated: gated on whether
    // the primary pass hit its cap (`__age_capped`), sized from the budget minus
    // purge's actual usage (`__purge_batches_used`), and resuming from the shared
    // cursor and counter state the primary pass left behind (#1342).
    let generated = repository_macro(
        quote! {
            Post,
            soft_delete,
            retention(after = "30d", basis = created_at, purge_deleted_after = "90d")
        },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("if __age_capped")
            && generated.contains("saturating_sub (__purge_batches_used)")
            && generated.contains("__age_last_id")
            && generated.contains("__age_batches"),
        "age phase must be able to reclaim the purge phase's unused batch capacity, \
         resuming from its own cursor: {generated}"
    );
}

#[test]
fn repository_macro_retention_single_branch_has_no_batch_borrowing_scaffolding() {
    // A single-branch policy (only `after`, no `purge_deleted_after`)
    // has nothing to borrow from or share with, so none of the
    // bidirectional borrowing plumbing (#1342 review rounds 11 and 13)
    // should be generated — it would be dead code and, since it's only
    // ever written inside an absent purge block, an unused-variable
    // warning under `-D warnings`.
    let generated = repository_macro(
        quote! { Post, retention(after = "30d", basis = created_at) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        !generated.contains("__age_capped")
            && !generated.contains("__purge_batches_used")
            && !generated.contains("saturating_sub"),
        "single-branch retention must not generate unused batch-borrowing scaffolding: \
         {generated}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_purge_delete_rechecks_deleted_at_at_delete_time() {
    // The purge branch's DELETE must re-check `deleted_at < cutoff`, not just
    // `id`, so a row concurrently `restore()`d between the SELECT and this DELETE
    // survives instead of being purged out from under the restore. Before the fix
    // `deleted_at . lt` appeared exactly once in the generated code, in the
    // SELECT's WHERE clause; after it appears twice — in the SELECT and as the
    // DELETE's second `.filter(...)` (#1342).
    let generated = repository_macro(
        quote! { Post, soft_delete, retention(purge_deleted_after = "90d") },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("diesel :: delete"),
        "purge_deleted_after must generate a DELETE: {generated}"
    );

    // Isolate the sweep-runner body: a soft_delete repository also
    // generates restore()/purge()/only_deleted() and soft-delete-aware
    // finder filters elsewhere, which reference `deleted_at` many times
    // and would make a whole-output count meaningless.
    let run_start = generated
        .find("fn __autumn_retention_run")
        .expect("__autumn_retention_run present");
    let run_region = &generated[run_start..(run_start + 4000).min(generated.len())];

    let deleted_at_count = run_region.matches("deleted_at").count();
    assert!(
        deleted_at_count >= 2,
        "the sweep body must reference deleted_at in both the SELECT and the DELETE's \
         re-check filter (found {deleted_at_count} time(s) in the sweep body): {run_region}"
    );
    // `__applied` proves the DELETE's actual affected-row count (not the
    // SELECT's candidate count) is what's added to rows_swept, so a row
    // excluded by the re-check filter isn't over-reported as swept.
    assert!(
        run_region.contains("__applied"),
        "rows_swept must be driven by the statement's actual affected-row count: {run_region}"
    );
}

#[test]
fn repository_macro_without_retention_generates_no_sweep() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    assert!(
        !generated.contains("__autumn_retention_sweep"),
        "a repository with no retention(...) must not generate a sweep method: {generated}"
    );
    assert!(
        !generated.contains("RetentionSweepDescriptor"),
        "a repository with no retention(...) must not register a descriptor: {generated}"
    );
}

#[cfg(feature = "retention")]
#[test]
fn repository_macro_soft_delete_retention_age_based_soft_deletes() {
    // Age-based retention on a soft-delete model must SET deleted_at, not
    // hard-delete: AC "soft-delete-aware" (issue #1342).
    let generated = repository_macro(
        quote! { Post, soft_delete, retention(after = "30d", basis = created_at) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("__autumn_retention_sweep"),
        "retention(...) must generate a sweep method: {generated}"
    );
    // The generated sweep body must reference deleted_at (soft-delete path).
    let sweep_start = generated
        .find("__autumn_retention_sweep")
        .expect("sweep method present");
    let sweep_region = &generated[sweep_start..(sweep_start + 4000).min(generated.len())];
    assert!(
        sweep_region.contains("deleted_at"),
        "soft-delete age-based sweep must reference deleted_at: {sweep_region}"
    );
}

// ── Ledgered entities (issue #1699) ──────────────────────────────

#[test]
fn ledgered_implies_versioned() {
    let tokens: proc_macro2::TokenStream = "Post, soft_delete, ledgered = true".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(config.ledgered, "ledgered = true must set the flag");
    assert!(
        config.versioned,
        "ledgered must imply versioned so the write paths append revisions"
    );
}

#[test]
fn ledgered_accepts_the_bare_marker() {
    let tokens: proc_macro2::TokenStream = "Post, soft_delete, ledgered".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(config.ledgered);
    assert!(config.versioned);
}

#[test]
fn ledgered_requires_soft_delete() {
    let tokens: proc_macro2::TokenStream = "Post, ledgered = true".parse().unwrap();
    let msg = parse_repo_args(tokens)
        .err()
        .expect("ledgered without soft_delete must be rejected")
        .to_string();
    assert!(
        msg.contains("soft_delete"),
        "the diagnostic must name soft_delete: {msg}"
    );
    assert!(
        msg.contains("hard"),
        "the diagnostic must explain that a hard delete erases ledgered history: {msg}"
    );
}

#[test]
fn ledgered_rejects_no_versioned_record_impl() {
    let tokens: proc_macro2::TokenStream =
        "Post, soft_delete, ledgered = true, no_versioned_record_impl"
            .parse()
            .unwrap();
    let msg = parse_repo_args(tokens)
        .err()
        .expect("ledgered needs the generated record impl")
        .to_string();
    assert!(msg.contains("no_versioned_record_impl"), "{msg}");
}

#[test]
fn ledgered_parses_a_valid_time_column() {
    let tokens: proc_macro2::TokenStream =
        "Post, soft_delete, ledgered(valid_time = \"effective_at\")"
            .parse()
            .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert!(config.ledgered);
    assert_eq!(config.ledger_valid_time.as_deref(), Some("effective_at"));
}

#[test]
fn ledgered_defaults_valid_time_to_transaction_time() {
    let tokens: proc_macro2::TokenStream = "Post, soft_delete, ledgered = true".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.ledger_valid_time, None);
}

#[test]
fn ledgered_parses_a_schema_version_and_an_upcast_hook() {
    let tokens: proc_macro2::TokenStream =
        "Post, soft_delete, ledgered(schema_version = 3, upcast = legacy::upcast_post)"
            .parse()
            .unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.ledger_schema_version, 3);
    let path = config.ledger_upcast.expect("the hook path");
    assert_eq!(quote! { #path }.to_string(), "legacy :: upcast_post");
}

#[test]
fn ledgered_defaults_to_schema_version_one_with_no_hook() {
    let tokens: proc_macro2::TokenStream = "Post, soft_delete, ledgered = true".parse().unwrap();
    let config = parse_repo_args(tokens).unwrap();
    assert_eq!(config.ledger_schema_version, 1);
    assert!(config.ledger_upcast.is_none());
}

#[test]
fn ledgered_rejects_schema_version_zero() {
    let tokens: proc_macro2::TokenStream = "Post, soft_delete, ledgered(schema_version = 0)"
        .parse()
        .unwrap();
    let msg = parse_repo_args(tokens)
        .err()
        .expect("version 0 names no shape")
        .to_string();
    assert!(msg.contains("schema_version = 0"), "{msg}");
}

#[test]
fn ledgered_rejects_an_upcast_hook_that_could_never_run() {
    for args in [
        "Post, soft_delete, ledgered(upcast = f)",
        "Post, soft_delete, ledgered(schema_version = 1, upcast = f)",
    ] {
        let tokens: proc_macro2::TokenStream = args.parse().unwrap();
        let msg = parse_repo_args(tokens)
            .err()
            .expect("a hook needs an older version to convert")
            .to_string();
        assert!(msg.contains("schema_version = 2"), "{args}: {msg}");
    }
}

#[test]
fn ledgered_rejects_a_non_numeric_schema_version() {
    let tokens: proc_macro2::TokenStream = "Post, soft_delete, ledgered(schema_version = \"2\")"
        .parse()
        .unwrap();
    assert!(parse_repo_args(tokens).is_err());
}

#[test]
fn ledgered_rejects_a_schema_version_that_overflows() {
    let tokens: proc_macro2::TokenStream =
        "Post, soft_delete, ledgered(schema_version = 99999999999)"
            .parse()
            .unwrap();
    assert!(parse_repo_args(tokens).is_err());
}

#[test]
fn schema_options_need_the_ledger() {
    let tokens: proc_macro2::TokenStream =
        "Post, soft_delete, ledgered(schema_version = 2), ledgered = false"
            .parse()
            .unwrap();
    let msg = parse_repo_args(tokens)
        .err()
        .expect("options without the ledger do nothing")
        .to_string();
    assert!(msg.contains("no effect without the ledger"), "{msg}");
}

#[test]
fn repository_macro_stamps_the_schema_version_before_the_append() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered(schema_version = 3, upcast = upcast_post) },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    // Each append site stamps first. So the first stamp comes before the
    // first append, and the counts match.
    let stamp = generated
        .find("stamp_schema_version")
        .expect("each snapshot is stamped");
    let append = generated
        .find("ledger :: append_revision (")
        .expect("the revision is appended");
    assert!(stamp < append, "the stamp must come before the append");
    assert_eq!(
        generated
            .matches("ledger :: stamp_schema_version (")
            .count(),
        generated.matches("ledger :: append_revision (").count()
            + generated.matches("ledger :: append_revisions (").count(),
        "every append site stamps its snapshot"
    );
    assert!(
        generated.contains("const LEDGER_SCHEMA_VERSION : u32 = 3"),
        "the record impl declares the version: {generated}"
    );
    assert!(
        generated.contains("upcast_post (from_version , snapshot)"),
        "the record impl calls the hook: {generated}"
    );
}

#[test]
fn repository_macro_upcasts_before_it_decodes_and_before_the_live_check() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let upcast = generated
        .find("Self :: __autumn_ledger_upcast (")
        .expect("the read path upcasts");
    let decode = generated[upcast..]
        .find("__autumn_commit_hook_from_value")
        .expect("the model is decoded after the upcast");
    assert!(decode > 0);
    assert!(
        generated.contains("ledger :: upcast_snapshot"),
        "the helper runs the shared upcast: {generated}"
    );
    assert!(
        generated.contains("snapshots_agree"),
        "the live check compares the columns both shapes have: {generated}"
    );
    assert!(
        !generated.contains("const LEDGER_SCHEMA_VERSION"),
        "a version 1 model keeps the trait default: {generated}"
    );
}

#[test]
fn repository_macro_ledgered_omits_purge() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        !generated.contains("fn purge"),
        "a ledgered repository must not expose the hard-delete escape hatch: {generated}"
    );
    assert!(
        generated.contains("fn restore"),
        "a ledgered repository keeps the soft-delete surface: {generated}"
    );
}

#[test]
fn repository_macro_ledgered_writes_revisions_on_every_write_path() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("ledger :: append_revision"),
        "a ledgered repository must append revisions: {generated}"
    );
    // Parity, not a floor: the ledger append is emitted from the same token
    // builder as the version-history write, so every history write site must
    // carry exactly one ledger append. The bulk sites call one flush, which
    // holds one of each batched call (#3345); these patterns also match them.
    // `repository_macro_ledgered_bulk_writes_append_in_batches` checks that
    // each bulk site collects a ledger row for each history row. A `>= 2` check would pass with 27 of
    // 28 write paths silently unledgered.
    let ledger_appends = generated.matches("ledger :: append_revision").count();
    let history_appends = generated
        .matches("version_history :: append_version_history")
        .count();
    assert_eq!(
        ledger_appends, history_appends,
        "every version-history write site must also append a ledger revision \
         ({ledger_appends} ledger vs {history_appends} history)"
    );
    assert!(history_appends > 0, "sanity: history writes are emitted");
    // What each append then does — read the database clock, the chain head, and
    // the high-water mark in one statement, allocate past the greater of head and
    // mark, insert the revision, and raise the mark in the same transaction
    // (#2323) — is no longer something this macro can get wrong per write path.
    // It is one runtime function, `ledger::append_revision`, covered by that
    // module's own tests. This macro's remaining obligation is the one asserted
    // above: that no write path skips it. The call must also carry the model-side
    // inputs the runtime cannot derive on its own.
    for field in [
        "table_name : \"posts\"",
        "record_id : __lg_record_id",
        "tenant_id : __lg_tenant_id",
        "snapshot : __lg_snapshot",
        "valid_from : __lg_valid_from",
    ] {
        assert!(
            generated.contains(field),
            "the ledger append must pass `{field}`: {generated}"
        );
    }
}

/// The bulk paths batch the history and ledger writes (#3345). A per-row
/// call there costs 5 statements for each row.
#[test]
fn repository_macro_ledgered_bulk_writes_append_in_batches() {
    let cases = [
        (
            quote! { Post, soft_delete, ledgered = true },
            &[
                "async fn save_many (",
                "async fn update_many (",
                "async fn delete_many (",
                "async fn upsert_many (",
            ][..],
        ),
        (
            quote! { Post, hooks = PostHooks, soft_delete, ledgered = true },
            &[
                "async fn save_many (",
                "async fn update_many (",
                "async fn delete_many (",
            ][..],
        ),
    ];
    for (attrs, methods) in cases {
        let generated = repository_macro(attrs, quote! { pub trait PostRepository {} }).to_string();
        for method in methods {
            let body = generated_fn(&generated, method);
            assert!(
                body.contains("Self :: __autumn_history_flush"),
                "{method} must flush one batch: {body}"
            );
            // Each history row has its ledger row, so no bulk site skips
            // the ledger.
            let history_rows = body.matches("__vh_batch . push (").count();
            assert!(history_rows > 0, "{method} must collect rows: {body}");
            assert_eq!(
                history_rows,
                body.matches("__lg_batch . push (").count(),
                "{method} must collect a ledger row for each history row: {body}"
            );
            for per_row in [
                "ledger :: append_revision (",
                "version_history :: append_version_history (",
            ] {
                assert!(
                    !body.contains(per_row),
                    "{method} must not call `{per_row}`: {body}"
                );
            }
        }
    }

    // The batch path of `save_many_skip_invalid` batches. Its per-row
    // fallback writes one row at a time.
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let body = generated_fn(&generated, "async fn save_many_skip_invalid (");
    assert!(body.contains("Self :: __autumn_history_flush"), "{body}");

    // The flush is emitted one time, and it sends the batched statements.
    assert_eq!(
        generated.matches("async fn __autumn_history_flush").count(),
        1
    );
    let flush = generated_fn(&generated, "async fn __autumn_history_flush");
    for batched in [
        "ledger :: append_revisions (",
        "version_history :: append_version_history_many (",
        "eq_any (__lg_chunk)",
    ] {
        assert!(
            flush.contains(batched),
            "the flush must call `{batched}`: {flush}"
        );
    }
}

#[test]
fn repository_macro_ledgered_restore_records_the_undelete() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // `restore` is the inverse of a ledgered delete, so it must append a
    // revision — otherwise as-of reports a deleted row that the table shows
    // as live, permanently, with `ledger_verify` none the wiser.
    let restore_body = generated_fn(&generated, "async fn restore");
    assert!(
        restore_body.contains("ledger :: append_revision"),
        "a ledgered restore must append a revision: {restore_body}"
    );
}

#[test]
fn repository_macro_unledgered_restore_is_unchanged() {
    let generated = repository_macro(
        quote! { Post, soft_delete, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    let restore_body = generated_fn(&generated, "async fn restore");
    assert!(
        !restore_body.contains("_autumn_ledger_revisions"),
        "an unledgered restore must be byte-for-byte as before: {restore_body}"
    );
}

#[test]
fn repository_macro_ledgered_generates_the_query_surface() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    for method in [
        "ledger_revisions",
        "ledger_revisions_page",
        "ledger_as_of",
        "ledger_as_of_at",
        "ledger_diff",
        "ledger_verify",
        "ledger_head",
        "ledger_high_water",
        "ledger_pin",
    ] {
        assert!(
            generated.contains(method),
            "a ledgered repository must generate {method}(): {generated}"
        );
    }
}

#[test]
fn repository_macro_ledgered_generates_the_record_impl() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("impl :: autumn_web :: ledger :: LedgeredRecord for Post"),
        "a ledgered repository must implement LedgeredRecord for the model: {generated}"
    );
    assert!(
        !generated.contains("fn ledger_valid_from"),
        "without valid_time = \"...\" the model takes the default \
         (valid time == transaction time): {generated}"
    );
}

fn ledger_append_for(op: &str) -> String {
    ledger_append_ts(
        "posts",
        op,
        &quote! { record },
        Some(&quote! { before }),
        &quote! { conn },
        &format_ident!("Post"),
    )
    .to_string()
}

#[test]
fn ledger_append_stamps_delete_and_restore_with_the_mutation_instant() {
    // #2326: a delete or restore must not inherit the row's old valid time.
    for op in ["delete", "restore"] {
        let generated = ledger_append_for(op);
        assert!(
            !generated.contains("ledger_valid_from"),
            "`{op}` must take the mutation instant, not the record's valid time: {generated}"
        );
    }
    for op in ["insert", "update"] {
        assert!(
            ledger_append_for(op).contains("ledger_valid_from (& __lg_row)"),
            "`{op}` must read the valid time of the reloaded row"
        );
    }
}

#[test]
fn ledger_append_refuses_a_non_finite_float_before_hashing() {
    // #2326: the check must run before the snapshot is taken.
    for op in ["insert", "update", "delete", "restore"] {
        // A trigger may write the float, so check the reloaded row.
        assert!(
            ledger_append_for(op).contains("__lg_row . __autumn_ledger_non_finite_column"),
            "`{op}` must check the reloaded row"
        );
    }
    // A delete or restore writes no float, so a legacy value that was there
    // before the write is not refused: the check is gated on the pre-write
    // row. A delete's record is its pre-delete load; a restore has `before`.
    assert!(
        ledger_append_for("delete")
            .contains("if (record) . __autumn_ledger_non_finite_column () . is_none ()"),
        "{}",
        ledger_append_for("delete")
    );
    assert!(
        ledger_append_for("restore")
            .contains("if (before) . __autumn_ledger_non_finite_column () . is_none ()"),
        "{}",
        ledger_append_for("restore")
    );
    for op in ["insert", "update"] {
        assert!(
            !ledger_append_for(op).contains(". is_none ()"),
            "`{op}` refuses any non-finite value"
        );
    }
    let generated = ledger_append_for("update");
    let check = generated
        .find("__autumn_ledger_non_finite_column")
        .expect("every ledger append must check for non-finite floats");
    let snapshot = generated
        .find("__autumn_commit_hook_to_value")
        .expect("snapshot is taken");
    assert!(
        check < snapshot,
        "check must precede the snapshot: {generated}"
    );
}

#[test]
fn ledger_append_refuses_a_tenant_change_on_every_mutation() {
    // #2319: a chain belongs to one tenant. An AFTER trigger can rewrite
    // `tenant_id` on any write, and no `RETURNING` row shows it, so every
    // write reloads the row, checks its tenant, and snapshots that row.
    for op in ["insert", "update", "delete", "restore"] {
        let generated = ledger_append_for(op);
        let reload = generated.find("__lg_after").expect("reloads the row");
        let check = generated[reload..]
            .find("refuse_tenant_change")
            .map(|at| reload + at)
            .expect("checks the reloaded row");
        let snapshot = generated
            .find("__lg_row . __autumn_commit_hook_to_value")
            .expect("snapshots the reloaded row");
        assert!(reload < check && check < snapshot, "{op}: {generated}");
        assert_eq!(
            generated.matches("__autumn_commit_hook_to_value").count(),
            1,
            "{op}: one snapshot, of the reloaded row"
        );
    }
    // An update or restore also compares the written row with the one
    // before, which catches a BEFORE trigger the reload cannot.
    for op in ["update", "restore"] {
        assert_eq!(
            ledger_append_for(op)
                .matches("refuse_tenant_change")
                .count(),
            2,
            "{op}"
        );
    }
}

#[test]
fn ledger_append_reads_the_tenant_from_the_ledgered_record() {
    // #2319: the writer and the type assertion share one source.
    let generated = ledger_append_for("insert");
    assert!(
        generated.contains("LedgeredRecord > :: ledger_tenant_id"),
        "{generated}"
    );
    assert!(!generated.contains("version_tenant_id"), "{generated}");
}

#[test]
fn a_tenant_scoped_ledgered_record_reads_a_non_null_tenant() {
    let generated = repository_macro(
        quote! { Post, tenant_scoped, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("LedgerTenantColumn :: ledger_tenant_id (& self . tenant_id)"),
        "{generated}"
    );

    let untenanted = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(!untenanted.contains("LedgerTenantColumn"), "{untenanted}");
}

#[test]
fn a_ledgered_repository_rejects_a_derived_delete() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! {
            pub trait PostRepository {
                fn delete_by_title(title: String) -> ();
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot declare a derived `delete_by_*` method"),
        "{generated}"
    );

    // Derived reads stay allowed, and an unledgered derived delete too.
    let reads = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! {
            pub trait PostRepository {
                fn find_by_title(title: String) -> Vec<Post>;
            }
        },
    )
    .to_string();
    assert!(!reads.contains("compile_error"), "{reads}");
    let plain = repository_macro(
        quote! { Post, soft_delete },
        quote! {
            pub trait PostRepository {
                fn delete_by_title(title: String) -> ();
            }
        },
    )
    .to_string();
    assert!(!plain.contains("compile_error"), "{plain}");
}

#[test]
fn ledger_reconstruction_refuses_an_unrecovered_envelope() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    assert!(
        generated.contains("ensure_snapshot_recoverable"),
        "as-of reconstruction must reject an unrecovered envelope: {generated}"
    );
    let guard = generated.find("ensure_snapshot_recoverable").unwrap();
    let decode = generated[guard..]
        .find("__autumn_commit_hook_from_value")
        .expect("the model is decoded after the guard");
    assert!(decode > 0);
}

#[test]
fn repository_macro_ledgered_valid_time_reads_the_declared_column() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered(valid_time = "effective_at") },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        generated.contains("fn ledger_valid_from"),
        "valid_time = \"...\" must override the default: {generated}"
    );
    assert!(
        generated.contains("self . effective_at"),
        "the override must read the declared column: {generated}"
    );
}

#[test]
fn repository_macro_ledgered_soft_delete_records_a_delete_revision() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    // The soft-delete write path must reach the ledger too: a delete is a
    // revision, not an absence of one. Match the `op:` field of the hash
    // input specifically — the bare `VersionOp :: Delete` token is also
    // emitted by the version-history row mapper, which every `versioned`
    // repository generates, so asserting on it would pass with the entire
    // ledger delete path removed.
    assert!(
        generated.contains("op : :: autumn_web :: version_history :: VersionOp :: Delete"),
        "a ledgered soft-delete must hash a delete revision: {generated}"
    );
    // And the snapshot it hashes must be the post-delete state: version
    // history's delete entry records the pre-delete load, which would make
    // as-of after a delete report `deleted_at: null`.
    assert!(
        generated.contains("__lg_row . __autumn_commit_hook_to_value"),
        "a ledgered delete revision must snapshot the reloaded row: {generated}"
    );
}

#[test]
fn repository_macro_ledgered_rejects_sensitive_columns() {
    let generated = repository_macro(
        quote! { Post, soft_delete, ledgered = true },
        quote! {
            #[version_history(sensitive = ["secret"])]
            pub trait PostRepository {}
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error"),
        "redacting a column on a ledgered entity must not compile: {generated}"
    );
    assert!(
        generated.contains("sensitive"),
        "the diagnostic must name the offending option: {generated}"
    );
}

#[test]
fn repository_macro_versioned_alone_emits_no_ledger_tokens() {
    let generated = repository_macro(
        quote! { Post, versioned = true },
        quote! { pub trait PostRepository {} },
    )
    .to_string();

    assert!(
        !generated.contains("_autumn_ledger_revisions"),
        "an unledgered versioned repository must be byte-for-byte unaffected: {generated}"
    );
    assert!(
        !generated.contains("ledger_as_of"),
        "an unledgered versioned repository gains no ledger surface: {generated}"
    );
}

#[test]
fn repository_macro_plain_repository_emits_no_ledger_tokens() {
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();

    assert!(
        !generated.contains("_autumn_ledger_revisions"),
        "{generated}"
    );
    assert!(!generated.contains("LedgeredRecord"), "{generated}");
}

/// Expansion-size budget for `#[repository]` (issue #2309 follow-up).
///
/// The generated source a repository contributes to its crate is a real,
/// measurable build cost — `#[repository]` costs roughly three times what
/// `#[model]` does in a release build, and autumn's own consolidated
/// `integration_tests` binary compiles 60 of them. Before the write paths
/// were hoisted into `autumn_web::{version_history, ledger, repository}`, a
/// `ledgered` repository expanded to just over 500 KB of Rust, because the
/// whole ledger append — two `QueryableByName` derives and a chain-state
/// struct included — was re-emitted at each of `vh_insert_ts`'s ~30 call
/// sites.
///
/// These ceilings are deliberately loose (roughly 15% of headroom over the
/// measured sizes): the point is to catch a *structural* regression — a
/// statement inlined back into a per-call-site fragment — not to force an
/// edit for every added method. Raise a number when the growth is
/// understood and intended; do not raise it to make a red build green.
#[test]
fn repository_expansion_stays_within_budget() {
    // (label, attribute args, ceiling in bytes of `TokenStream::to_string`)
    #[cfg_attr(not(feature = "api"), allow(unused_mut))]
    let mut budgets: Vec<(&str, proc_macro2::TokenStream, usize)> = vec![
        // Raised from 80_000 (#2364): each write descriptor gained a
        // `cascades_into` field, and each repository one name const.
        // Understood and intended: about 400 bytes.
        // Raised from 81_000 (#2520): the graph descriptor gained a
        // `crate_version` field, an `option_env!` match of about 170
        // bytes. Understood and intended.
        // Raised from 82_000: each repository emits `query()` and its
        // `ScopedQuerySource` impl, about 1,700 bytes (82,675 measured).
        // The growth is intended.
        ("plain", quote! { Post }, 84_000),
        // Raised from 89_000: each repository emits one
        // `__sqlite_repository_alias!` call (the `Sqlite<Trait>` name),
        // about 90 bytes. Understood and intended.
        // Raised from 90_000 and 103_000: the scoped query builder, as for
        // `plain`, plus its soft-delete and tenant filters (90,595 and
        // 103,643 measured). The growth is intended.
        ("soft_delete", quote! { Post, soft_delete }, 92_000),
        ("tenant_scoped", quote! { Post, tenant_scoped }, 105_000),
        // Raised from 98_000: on Postgres `search_page` reads its page and
        // total in one statement, so it emits a `SearchPageRow` struct and
        // keeps the COUNT as the past-the-end fallback (98,366 bytes).
        // Understood and intended.
        ("searchable", quote! { Post, searchable }, 101_000),
        ("versioned", quote! { Post, versioned = true }, 128_000),
        // Raised from 201_000 (#2490): `ledger_as_of_at`/`ledger_diff_at`
        // moved off a full-chain `ledger_revisions` read onto two new
        // bounded-lookup methods (`__autumn_ledger_revision_at`,
        // `__autumn_ledger_diff_revisions_at` — each carries its own
        // `QueryableByName` row struct per backend arm), so the ledgered
        // case grew from ~180 KB to 203,169 bytes. Understood and
        // intended; ~15% headroom kept over the new measured size.
        ("ledgered", quote! { Post, ledgered, soft_delete }, 234_000),
    ];
    // Raised from 95_000 (#2451): each repository publishes its
    // cascade consts. Understood and intended.
    // Raised from 96_000: the scoped query builder, as for `plain`
    // (97,013 measured). The growth is intended.
    #[cfg(feature = "api")]
    budgets.push(("api", quote! { Post, api = "/posts" }, 99_000));

    for (label, attr, ceiling) in budgets {
        let generated = repository_macro(attr, quote! { pub trait PostRepository {} }).to_string();
        assert!(
            !generated.contains("compile_error"),
            "the `{label}` budget case must expand cleanly: {generated}"
        );
        assert!(
            generated.len() <= ceiling,
            "`{label}` expands to {} bytes, over its {ceiling}-byte budget. Something \
             that used to be one runtime call is being emitted per call site again — \
             see `vh_insert_ts` / `ledger_append_ts` / the `dependent(...)` cascade \
             arms. Raise the ceiling only if the growth is understood and intended.",
            generated.len(),
        );
    }
}

#[cfg(feature = "position")]
#[test]
fn repository_macro_positioned_upsert_many_forces_single_row_chunks() {
    // #2240: `upsert_many` sends one `INSERT ... ON CONFLICT DO UPDATE`
    // per chunk (up to 1000 rows). If the changeset reassigns a scoped
    // `position` field, several same-scope rows can be rescoped in one
    // statement -- each row's compaction trigger only sees its own
    // pre-statement OLD position, so ranks can end up gapped or
    // duplicated (same root cause already fixed for update_many's scope
    // reassignment). Cap the chunk size at 1 whenever `position(...)` is
    // declared.
    let generated = repository_macro(
        quote! { Post, position },
        quote! { pub trait PostRepository {} },
    )
    .to_string();
    let anchor = generated
        .find("AutumnUpsertExecutionExt")
        .expect("upsert_many must still be generated for a position(...) repository");
    let chunk_def_pos = generated[anchor..]
        .find("let chunk_size")
        .expect("upsert_many must set chunk_size")
        + anchor;
    let chunk_def = &generated[chunk_def_pos..chunk_def_pos + 60];
    assert!(
        chunk_def.contains(": usize = 1 ;"),
        "position(...) must force upsert_many chunk size to a plain 1 row constant: {chunk_def}"
    );
    assert!(
        !chunk_def.contains("1000"),
        "position(...) must not leave a 1000-row upsert chunk cap in place: {chunk_def}"
    );
    let upsert_body_window = &generated[anchor..(anchor + 4000).min(generated.len())];
    assert!(
        !upsert_body_window.contains("__autumn_column_count"),
        "position(...) must skip the bind-param-based chunk cap entirely, not just cap it \
         at 1 -- clippy's min_max lint flags a `.min(1).max(1)` chain as dead code: \
         {upsert_body_window}"
    );
}

#[test]
fn repository_macro_non_positioned_upsert_many_keeps_bulk_chunk_cap() {
    // Sibling of the test above: a repository without `position(...)`
    // must keep the original 1000-row chunk cap, i.e. this fix must not
    // regress bulk upsert throughput for ordinary repositories.
    let generated =
        repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    let anchor = generated
        .find("AutumnUpsertExecutionExt")
        .expect("upsert_many must be generated");
    let chunk_def_pos = generated[anchor..]
        .find("let chunk_size = if cols")
        .expect("upsert_many must compute chunk_size from cols")
        + anchor;
    let chunk_def = &generated[chunk_def_pos..chunk_def_pos + 160];
    assert!(
        chunk_def.contains("1000"),
        "a non-position repository must keep the bulk 1000-row upsert chunk cap: {chunk_def}"
    );
}

// ── Rename-pipeline contract (#1828) ────────────────────────────────────
// Moved here from `autumn-macros-support::crate_path`'s tests when the DB
// macros were split into their own crates: this pipeline couples the
// macro's codegen with the shared crate-path rewrite, so it lives with
// the macro it exercises.

fn ts_string(ts: &proc_macro2::TokenStream) -> String {
    ts.to_string()
}

/// No genuine `::autumn_web` *token* path (crate-root anchored) may
/// survive `finalize`. `to_string()` renders a real `:: Ident ::` token
/// sequence with spaces around the identifier; a doc comment or string
/// literal's *contents* render with no such surrounding space, so this
/// specifically will not (and must not) flag those.
fn assert_no_leaked_autumn_web_token_path(s: &str) {
    assert!(
        !s.contains(":: autumn_web"),
        "leaked `::autumn_web` token path in: {s}"
    );
}

#[test]
fn repository_macro_pipeline_has_no_leaked_autumn_web_after_override() {
    use autumn_macros_support::crate_path::{finalize, set_target};

    let _guard = set_target(Some("renamed_autumn_web"));
    let generated = repository_macro(quote! { Post }, quote! { pub trait PostRepository {} });
    let rewritten = finalize(generated);
    let s = ts_string(&rewritten);
    assert_no_leaked_autumn_web_token_path(&s);
    assert!(s.contains("renamed_autumn_web"), "got: {s}");
}

// ── Echo: SQLite insert-fallback loop clone class (linked, not merged) ──
//
// `emit_hooked_insert_many` and `emit_plain_insert_many` each hand-write
// the same "insert one row at a time, short-circuit on the first error"
// loop for every tenant/validation branch they emit (see the doc
// comments above both functions): 15 copies in the two bulk files, byte-identical
// except for the one line naming the collection to iterate (`values` or
// `chunk.to_vec()`). This test fails the build the instant any copy
// drifts from the first, so a fix applied to one copy can no longer
// silently miss the other 14 the way it could before this test existed.
#[test]
fn sqlite_insert_fallback_loops_are_identical() {
    const START: &str = "let mut __autumn_inserted = ::std::vec::Vec::new();";
    const END: &str = "__autumn_res.map(|()| __autumn_inserted)";

    // The only line allowed to differ is the loop header: some callers
    // iterate `values` (an owned, pre-filtered Vec), others
    // `chunk.to_vec()` (the unfiltered slice). Blank it out before compare.
    fn normalize(block: &str) -> String {
        block
            .lines()
            .map(|line| {
                if line.trim_start().starts_with("for __autumn_row in") {
                    "        for __autumn_row in /* values | chunk.to_vec() */ {"
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    // The two bulk emitters hold every copy. This file is not read: it
    // holds the marker string literals above.
    let source = [
        include_str!("hooked_bulk.rs"),
        include_str!("plain_bulk.rs"),
    ]
    .concat();
    let source = source.as_str();

    let mut blocks = Vec::new();
    let mut from = 0usize;
    while let Some(rel_start) = source[from..].find(START) {
        let start = from + rel_start;
        let rel_end = source[start..]
            .find(END)
            .expect("every start marker must have a matching end marker");
        let end = start + rel_end + END.len();
        blocks.push(&source[start..end]);
        from = end;
    }

    assert_eq!(
        blocks.len(),
        15,
        "expected 15 copies of the SQLite insert-fallback loop (9 in \
         emit_hooked_insert_many, 6 in emit_plain_insert_many); the count \
         changed -- update this test, and consider whether the new count \
         and history finally clear Echo's bar for extracting a shared \
         `sqlite_insert_one_row_at_a_time` helper"
    );

    let first = normalize(blocks[0]);
    for (i, block) in blocks.iter().enumerate().skip(1) {
        assert_eq!(
            normalize(block),
            first,
            "SQLite insert-fallback loop #{i} has drifted from loop #0 -- \
             this is the exact disease this clone class exists to catch"
        );
    }
}

// ── Hooked update body clone class (linked, not merged) ──
//
// `emit_hooked_update` writes the update transaction five times (tenant
// scoped with and without `commit_hooks`, `commit_hooks`, `versioned`, and
// plain), each with a `lock_version` arm and a plain arm, and `emit_plain_save_update`
// writes its own. Every read there is followed by a write built from it
// (the whole draft, or a `lock_version` check), so every read must hold the row lock: without it a concurrent
// update of another column is overwritten by this one's stale read. The
// `versioned` and plain hooked arms missed that lock when the others gained
// it. This test fails when any copy reads the row without `maybe_for_update!`.
#[test]
fn every_update_copy_locks_the_row_it_reads() {
    let configs = [
        quote! { Post },
        quote! { Post, versioned = true },
        quote! { Post, tenant_scoped },
        quote! { Post, hooks = PostHooks },
        quote! { Post, hooks = PostHooks, versioned = true },
        quote! { Post, hooks = PostHooks, commit_hooks = true },
        quote! { Post, hooks = PostHooks, tenant_scoped },
        quote! { Post, hooks = PostHooks, tenant_scoped, commit_hooks = true },
    ];
    for config in configs {
        let label = config.to_string();
        let generated =
            repository_macro(config, quote! { pub trait PostRepository {} }).to_string();
        let section = update_section(&generated);
        let reads = section.matches(". first :: < Post > (conn)").count();
        let locked = section
            .matches(":: autumn_web :: maybe_for_update !")
            .count();
        // A hooked update reads in both arms; a plain one only in the
        // `lock_version` arm (its other arm is a blind changeset UPDATE).
        assert!(
            reads >= 1,
            "`{label}`: expected update to read the row: {section}"
        );
        assert_eq!(
            locked, reads,
            "`{label}`: {reads} row reads in update, only {locked} lock the row: {section}"
        );
    }
}

/// The refusal runs in every build, so the default build covers it too.
#[test]
fn feature_on_refuses_a_key_only_when_its_feature_is_off() {
    use syn::parse::Parser;
    let check = |enabled: bool| {
        syn::meta::parser(|meta| {
            super::parse::feature_on(&meta, enabled, "api", "repository-api")?;
            let _: syn::LitStr = meta.value()?.parse()?;
            Ok(())
        })
        .parse2(quote! { api = "/api/posts" })
    };
    assert!(check(true).is_ok());
    let Err(error) = check(false) else {
        panic!("a key whose feature is off must be refused");
    };
    assert_eq!(
        error.to_string(),
        super::parse::feature_off_message("api", "repository-api")
    );
}

#[cfg(not(feature = "api"))]
#[test]
fn api_key_without_the_api_feature_is_a_compile_error() {
    let Err(error) = parse_repo_args(quote! { Post, api = "/api/posts" }) else {
        panic!("the api key must be refused without the api feature");
    };
    assert_eq!(
        error.to_string(),
        super::parse::feature_off_message("api", "repository-api")
    );
}

#[cfg(not(feature = "api"))]
#[test]
fn a_repository_without_api_expands_without_the_api_feature() {
    let out = repository_macro(quote! { Post }, quote! { pub trait PostRepository {} }).to_string();
    assert!(!out.contains("compile_error"), "{out}");
    assert!(!out.contains("_api_list"), "{out}");
}

#[cfg(not(feature = "retention"))]
#[test]
fn retention_key_without_the_retention_feature_is_a_compile_error() {
    let Err(error) = parse_repo_args(quote! { Post, retention(after = "30d", basis = created_at) })
    else {
        panic!("the retention key must be refused without the retention feature");
    };
    assert_eq!(
        error.to_string(),
        super::parse::feature_off_message("retention", "repository-retention")
    );
}

#[cfg(not(feature = "position"))]
#[test]
fn position_key_without_the_position_feature_is_a_compile_error() {
    let Err(error) = parse_repo_args(quote! { Post, position }) else {
        panic!("the position key must be refused without the position feature");
    };
    assert_eq!(
        error.to_string(),
        super::parse::feature_off_message("position", "repository-position")
    );
}

// ── Scoped query builder ────────────────────────────────────────────────

/// Expand a repository and return the generated tokens as one string.
fn scoped_query_expansion(args: TokenStream) -> String {
    repository_macro(args, quote! { pub trait PostRepository {} }).to_string()
}

/// The body of the generated `__autumn_scoped_base`, up to the next
/// generated function.
fn scoped_base_body(generated: &str) -> &str {
    let start = generated
        .find("fn __autumn_scoped_base")
        .unwrap_or_else(|| panic!("expected the scoped base: {generated}"));
    let body = &generated[start..];
    let end = body
        .find("fn __autumn_scoped_load")
        .unwrap_or_else(|| panic!("expected the scoped load after the base: {body}"));
    &body[..end]
}

#[test]
fn every_repository_gets_a_query_entry_point_and_a_scoped_source() {
    let generated = scoped_query_expansion(quote! { Post, table = "posts" });
    assert!(
        generated.contains(
            "pub fn query (& self) -> :: autumn_web :: repository :: ScopedQuery < '_ , Self >"
        ),
        "{generated}"
    );
    assert!(
        generated.contains(":: autumn_web :: repository :: ScopedQuerySource for PgPostRepository"),
        "{generated}"
    );
    let base = scoped_base_body(&generated);
    assert!(
        !base.contains("tenant_id"),
        "no tenant column on a plain repository: {base}"
    );
    assert!(
        !base.contains("deleted_at"),
        "no soft-delete filter on a plain repository: {base}"
    );
    assert!(
        !generated.contains("SoftDeleteScoped for PgPostRepository"),
        "`with_deleted()` exists only on a soft-delete repository"
    );
}

#[test]
fn the_scoped_base_applies_the_tenant_predicate_unless_across_tenants() {
    let generated = scoped_query_expansion(quote! { Post, table = "posts", tenant_scoped });
    let base = scoped_base_body(&generated);
    assert!(base.contains("self . across_tenants"), "{base}");
    assert!(base.contains("current_tenant_string"), "{base}");
    assert!(base.contains("posts :: tenant_id . eq"), "{base}");
}

#[test]
fn the_scoped_base_applies_the_soft_delete_filter_unless_with_deleted() {
    let generated = scoped_query_expansion(quote! { Post, table = "posts", soft_delete });
    let base = scoped_base_body(&generated);
    assert!(base.contains("include_deleted"), "{base}");
    assert!(base.contains("posts :: deleted_at . is_null ()"), "{base}");
    assert!(
        generated.contains(":: autumn_web :: repository :: SoftDeleteScoped for PgPostRepository"),
        "{generated}"
    );
}

#[test]
fn the_scoped_load_reads_through_the_read_route() {
    let generated = scoped_query_expansion(quote! { Post, table = "posts" });
    let start = generated
        .find("fn __autumn_scoped_load")
        .expect("scoped load");
    let load = &generated[start..];
    let end = load.find("__autumn_acquire").expect("a connection acquire");
    assert!(
        load[end..].starts_with("__autumn_acquire_read_conn"),
        "the builder reads through the read route, not the primary: {load}"
    );
}

#[test]
fn a_sharded_tenant_repository_refuses_an_across_tenants_scoped_query() {
    let generated =
        scoped_query_expansion(quote! { Post, table = "posts", tenant_scoped, sharded });
    let base = scoped_base_body(&generated);
    assert!(
        base.contains("cross-shard scoped queries are not supported"),
        "{base}"
    );
}
