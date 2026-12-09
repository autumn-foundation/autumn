//! The cache-coherence mutation surface (#1716).

use autumn_macros_support::cascade::{
    CASCADE_LEVELS, CascadeLeg, any_const, cascade_level, level_name,
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Ident, ItemTrait, LitStr, TraitItem};

use super::config::{DependentAction, MethodCoherence, RepoConfig};
use super::derived::parse_query_name;

// ── #1716: cache-coherence mutation surface ──────────────────────────

/// Write methods every `#[repository]` generates, whatever its configuration.
pub(super) const ALWAYS_GENERATED_WRITES: &[&str] = &[
    "save",
    "update",
    "delete_by_id",
    "save_many",
    "save_many_skip_invalid",
    "update_many",
    "delete_many",
];

/// The ordered-list mutations `position(...)` adds (issue #1358).
pub(super) const POSITION_WRITES: &[&str] = &[
    "move_to",
    "move_before",
    "move_after",
    "move_up",
    "move_down",
];

/// Every method on this repository that mutates the model's table.
///
/// The cache-coherence gate is model-granular, so for a write against this
/// model's own table the list decides how *precisely* a violation can be named,
/// not whether it is caught: `save`, `update` and `delete_by_id` are
/// unconditional, so a model with any repository at all always has at least one
/// registered mutation. `find_or_create_by_*` and the retention sweep are
/// therefore rolled up rather than enumerated — they write the same table those
/// three do.
///
/// Two families are genuinely *not* covered and are named in the manifest's
/// `excluded` list rather than pretended away: a many-to-many `add_*`/`remove_*`
/// helper writes the JOIN table, and a `counter_cache` write updates the
/// PARENT's table (a fact declared on the model, which this macro cannot see).
/// A `dependent(...)` cascade IS covered — see [`dependent_child_models`].
///
/// Returns the names sorted and deduplicated.
pub(super) fn write_method_names(config: &RepoConfig, trait_def: &ItemTrait) -> Vec<String> {
    let mut names: Vec<String> = ALWAYS_GENERATED_WRITES
        .iter()
        .map(|s| (*s).to_string())
        .collect();

    // Mirrors `upsert_many_trait_method`'s own condition.
    if config.hooks_type.is_none() && !config.no_upsert_trait {
        names.push("upsert_many".to_string());
    }
    if config.soft_delete {
        names.push("restore".to_string());
        // A ledgered repository never generates `purge`: a hard DELETE would
        // erase the row the ledger reconstructs.
        if !config.ledgered {
            names.push("purge".to_string());
        }
    }
    if config.position.is_some() {
        names.extend(POSITION_WRITES.iter().map(|s| (*s).to_string()));
    }

    // Derived queries: only the `delete_by_*` family writes.
    for item in &trait_def.items {
        if let TraitItem::Fn(method) = item {
            let name = method.sig.ident.to_string();
            if parse_query_name(&name).is_some_and(|q| q.prefix == "delete") {
                names.push(name);
            }
        }
    }

    names.sort();
    names.dedup();
    names
}

/// Read `#[invalidates(...)]` / `#[acknowledge_stale(reason = "…")]` off the
/// declared trait's methods.
///
/// The macro regenerates the trait from scratch, so these attributes are
/// consumed here and never reach the emitted code — which is also why an
/// unrecognized shape has to be a hard error: a silently-dropped invalidation
/// edge is exactly the bug this feature exists to prevent.
pub(super) fn parse_method_coherence_attrs(
    trait_def: &ItemTrait,
) -> syn::Result<std::collections::HashMap<String, MethodCoherence>> {
    let mut out: std::collections::HashMap<String, MethodCoherence> =
        std::collections::HashMap::new();

    for item in &trait_def.items {
        let TraitItem::Fn(method) = item else {
            continue;
        };
        let name = method.sig.ident.to_string();
        for attr in &method.attrs {
            if attr.path().is_ident("invalidates") {
                let paths = attr.parse_args_with(
                    syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
                )?;
                if paths.is_empty() {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "`#[invalidates(...)]` must name at least one #[cached] function, \
                         e.g. `#[invalidates(crate::views::recent_posts)]`",
                    ));
                }
                out.entry(name.clone())
                    .or_default()
                    .invalidates
                    .extend(paths);
            } else if attr.path().is_ident("acknowledge_stale") {
                let mut reason: Option<LitStr> = None;
                attr.parse_nested_meta(|nested| {
                    if nested.path.is_ident("reason") {
                        reason = Some(nested.value()?.parse()?);
                        Ok(())
                    } else {
                        Err(nested.error(
                            "unknown key: `#[acknowledge_stale(reason = \"…\")]` takes only \
                             `reason`",
                        ))
                    }
                })?;
                let Some(reason) = reason else {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "`#[acknowledge_stale]` requires a reason: \
                         `#[acknowledge_stale(reason = \"…\")]`",
                    ));
                };
                if reason.value().trim().is_empty() {
                    return Err(syn::Error::new_spanned(
                        &reason,
                        "`acknowledge_stale` requires a non-empty reason: it is the only record \
                         of why this write is allowed to strand a cached read",
                    ));
                }
                out.entry(name.clone()).or_default().acknowledge_stale = Some(reason.value());
            }
        }
    }

    Ok(out)
}

/// Rewrite `crate::views::recent_posts` to the companion item `#[cached]`
/// generates beside that function, e.g.
/// `crate::views::__AUTUMN_CACHE_READ_ID__recent_posts`.
///
/// This is what makes an invalidation edge unfakeable: the path has to resolve,
/// so naming a function that is not `#[cached]` — or misspelling one that is —
/// is a rustc error at the write site rather than an unmatched string in the
/// manifest.
pub(super) fn cached_read_companion_path(path: &syn::Path, prefix: &str) -> syn::Path {
    let mut companion = path.clone();
    if let Some(last) = companion.segments.last_mut() {
        last.ident = format_ident!("{}{}", prefix, last.ident);
    }
    companion
}

/// The child repositories a `dependent(...)` cascade actually writes through.
///
/// A `dependent(PgCommentRepository, fk = "post_id", on_delete = destroy)`
/// clause makes `delete_by_id`/`delete_many` delete or nullify rows in the
/// CHILD's table. Registering those writes under the parent model only would be
/// a false pass: a cached read derived from `Comment` really is stranded by
/// `PostRepository::delete_by_id`.
///
/// `on_delete = restrict` is excluded, because that action only *probes* for
/// child rows and then either rejects the parent delete or proceeds when there
/// are none — it never writes the child's table. Registering it would demand an
/// invalidation for a read that cannot go stale, and a gate that fails correct
/// code is a gate that gets deleted.
///
/// Returns each child repository path and whether the cascade recurses into it,
/// deduplicated by rendered form. The
/// model is NOT inferred from the repository's type name — see
/// `__AUTUMN_MODEL_NAME` in [`generate_coherence_items`] for why that guess is
/// wrong exactly where it matters.
pub(super) fn dependent_child_repositories(config: &RepoConfig) -> Vec<(syn::Path, bool)> {
    let mut children: Vec<(String, syn::Path, bool)> = Vec::new();
    for dep in config
        .dependents
        .iter()
        .filter(|dep| dep.action != DependentAction::Restrict)
    {
        let child = &dep.child_repo;
        let rendered = quote!(#child).to_string();
        // Only `destroy` runs the child's own cascade. `nullify` and
        // `delete_all` are one statement on the child table.
        let recurses = dep.action == DependentAction::Destroy;
        if let Some(seen) = children.iter_mut().find(|(r, _, _)| *r == rendered) {
            seen.2 |= recurses;
        } else {
            children.push((rendered, dep.child_repo.clone(), recurses));
        }
    }
    children.into_iter().map(|(_, p, r)| (p, r)).collect()
}

/// The `__AUTUMN_CASCADE_{k}` consts: the models a delete also writes, at each
/// depth.
///
/// A `dependent(..)` clause is authoritative when present, as it is at run
/// time. A `restrict` leg writes nothing. A `destroy` leg runs the child's own
/// cascade. A repository that cascades into itself adds nothing. Each level
/// reads only the level below it, so a cascade that loops is no const cycle.
pub(super) fn cascade_levels(config: &RepoConfig, pg_name: &Ident) -> TokenStream {
    let level_consts = |any: TokenStream, expr_of: &dyn Fn(usize) -> TokenStream| {
        let levels = (0..CASCADE_LEVELS).map(|k| {
            let name = level_name(k);
            let expr = expr_of(k);
            quote! {
                #[doc(hidden)]
                pub const #name: ::autumn_web::agent_authority::CascadeLevel = #expr;
            }
        });
        quote! {
            #[doc(hidden)]
            pub const __AUTUMN_CASCADE_ANY: bool = #any;
            #(#levels)*
        }
    };
    if config.dependents.is_empty() {
        let model = &config.model_name;
        // The inherent consts of `#[model]` win over the trait defaults.
        let any = quote! {{
            use ::autumn_web::repository::AutumnDependents as _;
            #model::DEPENDENT_CASCADE_ANY
        }};
        return level_consts(any, &|k| {
            let name = format_ident!("DEPENDENT_CASCADE_{}", k);
            quote! {{
                use ::autumn_web::repository::AutumnDependents as _;
                #model::#name
            }}
        });
    }
    let mut legs: Vec<CascadeLeg> = Vec::new();
    for dep in config
        .dependents
        .iter()
        .filter(|dep| dep.action != DependentAction::Restrict)
    {
        let child = &dep.child_repo;
        // Only the bare name is proven to be this repository. A qualified path
        // can name another repository with the same type name, and a macro
        // cannot resolve paths. Keeping that leg can only refuse a governed
        // delete. Skipping it could hide a model.
        if child.is_ident(pg_name) {
            continue;
        }
        let rendered = quote!(#child).to_string();
        let destroy = dep.action == DependentAction::Destroy;
        // One child can appear in several clauses. The runtime runs each, so
        // the child's own cascade counts if any clause destroys.
        if let Some(seen) = legs.iter_mut().find(|l| l.child.to_string() == rendered) {
            seen.destroy |= destroy;
            continue;
        }
        legs.push(CascadeLeg {
            model: quote! { #child::__AUTUMN_MODEL_IDENT },
            child: quote! { #child },
            destroy,
        });
    }
    level_consts(any_const(&legs), &|k| cascade_level(&legs, k))
}

/// Write methods that run the `dependent(...)` cascade.
pub(super) const CASCADING_WRITES: &[&str] = &["delete_by_id", "delete_many"];

/// Registrations for the writes a `dependent(...)` cascade performs against the
/// CHILD's rows.
///
/// Without these the gate reports a clean build for a cached read the cascade
/// really does strand: `PostRepository::delete_by_id` deletes `Comment` rows,
/// but registering only the parent model would never intersect a read derived
/// from `Comment`.
pub(super) fn cascade_mutation_registrations(
    config: &RepoConfig,
    overrides: &std::collections::HashMap<String, MethodCoherence>,
    writes: &[String],
    trait_name_str: &str,
) -> Vec<TokenStream> {
    let child_repos = dependent_child_repositories(config);
    CASCADING_WRITES
        .iter()
        .filter(|method| writes.contains(&(*method).to_string()))
        .flat_map(|method| -> Vec<TokenStream> {
            let edges: Vec<syn::Path> = config
                .invalidates
                .iter()
                .chain(
                    overrides
                        .get(*method)
                        .into_iter()
                        .flat_map(|o| o.invalidates.iter()),
                )
                .map(|p| cached_read_companion_path(p, "__AUTUMN_CACHE_READ_ID__"))
                .collect();
            let acknowledged = overrides
                .get(*method)
                .and_then(|o| o.acknowledge_stale.as_ref())
                .or(config.acknowledge_stale.as_ref())
                .map_or_else(
                    || quote! { ::core::option::Option::None },
                    |reason| quote! { ::core::option::Option::Some(#reason) },
                );
            child_repos
                .iter()
                .map(|(child, recurses)| {
                    let (edges, acknowledged) = (edges.clone(), acknowledged.clone());
                    let recurses = *recurses;
                    quote! {
                    ::autumn_web::reexports::inventory::submit! {
                        ::autumn_web::cache::coherence::MutationDescriptor {
                            repository: #trait_name_str,
                            method: #method,
                            // The child repository publishes its own model, so
                            // an escape-hatch name like `ModerationRepository`
                            // over a `Comment` model resolves correctly.
                            model: <#child>::__AUTUMN_MODEL_NAME,
                            // Empty rather than guessed: the child's table name
                            // lives on ITS `#[repository]`, which may override
                            // the inferred one, and a wrong table string in the
                            // manifest is worse than an absent one. Matching is
                            // on the model, so nothing is lost.
                            table: "",
                            invalidates: &[#(#edges),*],
                            acknowledged_stale: #acknowledged,
                            location: concat!(file!(), ":", line!()),
                            cascades_into: ::core::option::Option::Some(
                                (<#child>::__AUTUMN_REPOSITORY_NAME, #recurses)
                            ),
                        }
                    }
                    }
                })
                .collect()
        })
        .collect()
}

/// Reject a cache-coherence attribute on a method that generates no write.
///
/// The trait is regenerated from scratch, so an attribute the macro does not
/// consume vanishes without a trace — and a silently-dropped invalidation edge
/// is exactly the bug this feature exists to prevent.
pub(super) fn reject_orphaned_coherence_attrs(
    trait_def: &ItemTrait,
    overrides: &std::collections::HashMap<String, MethodCoherence>,
    writes: &[String],
) -> syn::Result<()> {
    let Some(orphan) = overrides.keys().find(|name| !writes.contains(name)) else {
        return Ok(());
    };
    // Point the error at the method's own ident so the fix is where the reader
    // is looking.
    let span = trait_def
        .items
        .iter()
        .find_map(|item| match item {
            TraitItem::Fn(f) if f.sig.ident == **orphan => Some(f.sig.ident.span()),
            _ => None,
        })
        .unwrap_or_else(proc_macro2::Span::call_site);
    Err(syn::Error::new(
        span,
        format!(
            "`{orphan}` is not a write method, so a cache-coherence attribute on it would \
             never reach the manifest. Only the generated mutations carry one: {}. Move the \
             attribute to the `#[repository(...)]` attribute to cover every write.",
            writes.join(", ")
        ),
    ))
}

/// The generated invalidators for a repository with declared edges (#1716,
/// #3056): sync, async, and the hidden hook each write runs when it ends.
pub(super) fn declared_invalidator(declared_edges: &[syn::Path], pg_name: &Ident) -> TokenStream {
    // Reference the id CONSTANT, not the generated invalidator function:
    // a mistyped edge then produces one "cannot find value" error naming
    // the user's own path, rather than two errors that also leak the
    // invalidator's mangled name.
    let ids: Vec<syn::Path> = declared_edges
        .iter()
        .map(|p| cached_read_companion_path(p, "__AUTUMN_CACHE_READ_ID__"))
        .collect();
    quote! {
        impl #pg_name {
            /// Drop every cached read this repository declares it
            /// invalidates.
            ///
            /// Returns whether every one of them was invalidated
            /// **completely** — see
            /// [`autumn_web::cache::coherence::invalidate_namespace`]. It is
            /// `false` when a registered cache backend cannot drop a
            /// namespace; the shipped `MokaCache` and `RedisCache` both can.
            ///
            /// Each generated write calls the async form when it ends
            /// (#3056). Call this only for a write that does not use this
            /// repository. Prefer `invalidate_declared_caches_async`: this
            /// form blocks on a network backend.
            #[must_use = "an ignored `false` means the cached value is still being served"]
            pub fn invalidate_declared_caches() -> bool {
                let mut __autumn_complete = true;
                #(
                    __autumn_complete &=
                        ::autumn_web::cache::coherence::invalidate_namespace(#ids);
                )*
                __autumn_complete
            }

            /// Async form of `invalidate_declared_caches`, with the same
            /// result. It does not block a runtime worker. A `false` is also
            /// logged and counted in `autumn_cache_invalidation_failures_total`.
            ///
            /// Each write method of this repository calls it after it
            /// commits (#3056), so an app does not have to.
            #[must_use = "an ignored `false` means the cached value is still being served"]
            pub async fn invalidate_declared_caches_async() -> bool {
                let mut __autumn_complete = true;
                #(
                    __autumn_complete &=
                        ::autumn_web::cache::coherence::invalidate_namespace_async(#ids).await;
                )*
                __autumn_complete
            }

            /// The invalidation each write runs when it ends (#3056).
            /// A failure does not fail the write: it is logged and counted
            /// where it happens.
            #[doc(hidden)]
            fn __autumn_invalidate_after_commit()
                -> ::autumn_web::cache::CacheFuture<'static, bool>
            {
                ::std::boxed::Box::pin(Self::invalidate_declared_caches_async())
            }
        }
    }
}

/// The `inventory` registrations and invalidator this repository publishes for
/// the cache-coherence manifest (#1716).
pub(super) fn generate_coherence_items(
    config: &RepoConfig,
    trait_def: &ItemTrait,
    pg_name: &Ident,
) -> syn::Result<TokenStream> {
    let overrides = parse_method_coherence_attrs(trait_def)?;
    let model_name = &config.model_name;
    // The grant spells the model as source does, and `r#Type` is written
    // `Type` there: `stringify!` would have kept the `r#`.
    let model_ident = {
        let spelled = model_name.to_string();
        spelled.strip_prefix("r#").unwrap_or(&spelled).to_string()
    };
    let table_name = &config.table_name;
    let trait_name_str = trait_def.ident.to_string();
    let writes = write_method_names(config, trait_def);

    reject_orphaned_coherence_attrs(trait_def, &overrides, &writes)?;

    let submissions: Vec<TokenStream> = writes
        .clone()
        .into_iter()
        .map(|method| {
            let method_override = overrides.get(&method);
            // Trait-level edges apply to every write; a method-level edge adds
            // to them rather than replacing them, so annotating one method can
            // never silently drop the repository-wide declaration.
            let edges: Vec<syn::Path> = config
                .invalidates
                .iter()
                .chain(
                    method_override
                        .into_iter()
                        .flat_map(|o| o.invalidates.iter()),
                )
                .map(|p| cached_read_companion_path(p, "__AUTUMN_CACHE_READ_ID__"))
                .collect();
            let acknowledged = method_override
                .and_then(|o| o.acknowledge_stale.as_ref())
                .or(config.acknowledge_stale.as_ref())
                .map_or_else(
                    || quote! { ::core::option::Option::None },
                    |reason| quote! { ::core::option::Option::Some(#reason) },
                );
            quote! {
                ::autumn_web::reexports::inventory::submit! {
                    ::autumn_web::cache::coherence::MutationDescriptor {
                        repository: #trait_name_str,
                        method: #method,
                        model: || ::core::any::type_name::<#model_name>(),
                        table: #table_name,
                        invalidates: &[#(#edges),*],
                        acknowledged_stale: #acknowledged,
                        location: concat!(file!(), ":", line!()),
                        cascades_into: ::core::option::Option::None,
                    }
                }
            }
        })
        .collect();

    // The repository-wide invalidator: one call that drops every cached read
    // this repository declares it dirties, from EITHER the attribute or a
    // method-level `#[invalidates(...)]`. Method-level edges are folded in
    // deliberately: over-invalidating is safe, whereas an edge that discharges
    // the gate with no callable counterpart is the paperwork this feature
    // exists to prevent. Emitted only when edges exist, so an untouched
    // repository's generated output is unchanged.
    let mut declared_edges: Vec<syn::Path> = config.invalidates.clone();
    for name in &writes {
        if let Some(entry) = overrides.get(name) {
            declared_edges.extend(entry.invalidates.iter().cloned());
        }
    }
    // Published unconditionally so a PARENT repository's `dependent(...)` cascade
    // can name this child's model instead of guessing it from the repository's
    // type name. The guess is wrong for the supported escape hatch where they
    // differ — `#[repository(Comment)] trait ModerationRepository` — and a wrong
    // model means the cascade intersects nothing and the audit reports clean.
    let cascade_consts = cascade_levels(config, pg_name);
    let published_model = quote! {
        impl #pg_name {
            /// The model this repository writes, for the cache-coherence
            /// manifest (#1716). Read by a parent repository's `dependent(...)`
            /// cascade registration.
            #[doc(hidden)]
            pub const __AUTUMN_MODEL_NAME: fn() -> &'static ::core::primitive::str =
                || ::core::any::type_name::<#model_name>();

            #[doc(hidden)]
            pub const __AUTUMN_REPOSITORY_NAME: &'static ::core::primitive::str =
                #trait_name_str;

            /// The model this repository writes, unqualified — the subject an
            /// agent-authority grant names (#1691). `__AUTUMN_MODEL_NAME`
            /// carries the full `type_name` path, which no grant can be
            /// expected to spell; this is the last segment alone, readable in
            /// const context so the authority assertion works across crates.
            #[doc(hidden)]
            pub const __AUTUMN_MODEL_IDENT: &'static ::core::primitive::str = #model_ident;

            #cascade_consts
        }
    };

    let invalidator = if declared_edges.is_empty() {
        quote! {}
    } else {
        declared_invalidator(&declared_edges, pg_name)
    };

    let cascade_submissions =
        cascade_mutation_registrations(config, &overrides, &writes, &trait_name_str);

    Ok(quote! {
        #published_model
        #(#submissions)*
        #(#cascade_submissions)*
        #invalidator
    })
}
