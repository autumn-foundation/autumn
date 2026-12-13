//! Dependent, counter cache and many-to-many helpers.

use proc_macro2::TokenStream;
use quote::{ToTokens as _, format_ident, quote};

use autumn_macros_support::cascade::{CASCADE_LEVELS, CascadeLeg, any_const, cascade_level};
use autumn_macros_support::naming::{infer_table_name, pascal_to_snake};
use autumn_macros_support::schema::has_attr;

use super::associations::{Association, DependentAction, counter_cache_column, option_inner};
use super::columns::{
    diesel_column_name, field_has_diesel_column_name, is_deleted_at_field, is_tenant_id_field,
    unraw_ident,
};
use super::derivation::{
    DerivationDecl, DerivationTransform, derivation_fk, derivation_name, derivation_parent_pk,
    derivation_parent_table,
};
use super::filter::{expr_mentions_field, filter_field_map, lower_filter, tenant_text_body};

/// Whether a type is `i64`, however it is spelled.
///
/// An `i64` contribution is read as-is; the narrower widths go through
/// `i64::from`.
pub(super) fn is_i64_type(ty: &syn::Type) -> bool {
    let syn::Type::Path(path) = ty else {
        return false;
    };
    path.path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "i64")
}

/// Whether a type is one of the integer widths `sum(<field>)` accepts.
pub(super) fn is_sum_integer_type(ty: &syn::Type) -> bool {
    let syn::Type::Path(path) = ty else {
        return false;
    };
    path.path.segments.last().is_some_and(|segment| {
        matches!(
            segment.ident.to_string().as_str(),
            "i8" | "i16" | "i32" | "i64"
        )
    })
}

/// The singular form used to derive a many-to-many association's mutation
/// helper names (`add_{singular}`, `remove_{singular}`).
///
/// Derived from the association's *target type* name (its `pascal_to_snake`),
/// **not** by de-pluralizing the accessor name. A type's singular comes from
/// the type — `Category` → `category`, `Person` → `person` — independent of
/// how its plural accessor is spelled. This keeps the smart-pluralized
/// accessor name (`categories`, `people`) while still yielding correct helpers
/// (`add_category`, `add_person`). De-pluralizing the accessor by stripping a
/// trailing `s` regressed here once the accessor started using the smart
/// pluralizer (#1753): `categories` → `categorie`, `people` → `people`.
pub(super) fn m2m_mutation_singular(target: &syn::Ident) -> String {
    pascal_to_snake(&target.to_string())
}

/// The *resolved* singular for an association's `add_`/`remove_` mutation
/// helpers: the explicit per-association `helper = "..."` override when present,
/// otherwise the target-type-derived singular.
///
/// The override is the escape hatch (#1785) that lets a model declare more than
/// one many-to-many association to the *same* target type — e.g. `followers`
/// and `following`, both `#[has_many(User, through = Friendship, ...)]` — by
/// giving each a distinct `helper` (`add_follower` vs. `add_following`) instead
/// of the colliding target-derived `add_user`. It is opt-in and explicit: no
/// inference/inverse-inflection (deliberately avoided as the fragile class of
/// bug #1779 fixed).
pub(super) fn resolved_m2m_singular(assoc: &Association) -> String {
    assoc
        .helper
        .clone()
        .unwrap_or_else(|| m2m_mutation_singular(&assoc.target))
}

/// Reject a model whose many-to-many associations would generate colliding
/// `add_*`/`remove_*`/`set_*` mutation helper names (e.g. two `through =`
/// associations that both derive `add_tag`), rather than emitting a trait
/// with duplicate method definitions.
pub(super) fn check_m2m_mutation_name_collisions(assocs: &[Association]) -> syn::Result<()> {
    let mut seen: std::collections::HashMap<String, &syn::Ident> = std::collections::HashMap::new();
    for assoc in assocs {
        if assoc.through.is_none() {
            continue;
        }
        let singular = resolved_m2m_singular(assoc);
        if seen.insert(singular.clone(), &assoc.target).is_some() {
            return Err(syn::Error::new_spanned(
                &assoc.target,
                format!(
                    "many-to-many association `{}` (target `{}`) resolves to the \
                     same mutation helpers `add_{singular}`/`remove_{singular}` \
                     as another `through =` association on this model. Two m2m \
                     associations to the same target type would otherwise \
                     generate colliding helpers. Give at least one an explicit \
                     per-association override, e.g. `#[has_many({}, through = \
                     ..., helper = \"...\")]`, so each gets a distinct \
                     `add_`/`remove_` name (the followers/following-through-a-\
                     join pattern) — see \
                     https://github.com/autumn-foundation/autumn/issues/1785",
                    assoc.name, assoc.target, assoc.target,
                ),
            ));
        }
    }
    Ok(())
}

/// Whether an attribute is one of the association declarations consumed by
/// `#[model]` (and therefore must not be re-emitted onto the Diesel struct).
pub(super) fn is_association_attr(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("belongs_to")
        || attr.path().is_ident("has_many")
        || attr.path().is_ident("has_one")
}

/// Emit the inherent `dependents()` associated function on the model (#1738):
/// the runtime dependent-cascade specs the parent repository's generated
/// `delete_by_id` iterates. Only produced when at least one `#[has_many]` /
/// `#[has_one]` association declares `dependent = <action>`; otherwise the
/// blanket [`AutumnDependents`] impl supplies an empty slice and this emits
/// nothing (so a model without dependents keeps its exact prior codegen).
///
/// Each dependent association resolves its child repository through the
/// `Pg{Child}Repository` naming convention and generates a type-erased thunk
/// into that repository's `__autumn_apply_dependent_on_conn` leaf executor. The
/// thunk owns the child repository across the (immediately awaited) cascade,
/// mirroring the repository-attribute cascade's inline call so the lifetimes of
/// the borrowed connection / visited set line up.
pub(super) fn emit_dependents_impl(
    model_ident: &syn::Ident,
    assocs: &[Association],
) -> TokenStream {
    let deps: Vec<&Association> = assocs.iter().filter(|a| a.dependent.is_some()).collect();
    if deps.is_empty() {
        return quote! {};
    }

    let mut thunk_fns: Vec<TokenStream> = Vec::new();
    let mut spec_entries: Vec<TokenStream> = Vec::new();
    for (i, assoc) in deps.iter().enumerate() {
        let action = assoc.dependent.expect("filtered to Some above");
        let action_variant = action.variant_ident();
        let fk = &assoc.fk;
        // Naming convention: the child model `Comment` is served by
        // `PgCommentRepository` (its `#[repository]` trait `CommentRepository`
        // expands to `Pg{trait}`). A child whose repository does not follow this
        // convention (or lives in another crate) uses the repository-attribute
        // `dependent(...)` escape hatch instead.
        let child_repo = format_ident!("Pg{}Repository", assoc.target);
        let thunk_ident = format_ident!("__autumn_dependent_cascade_{}", i);
        let mut emit_thunk = |ident: &proc_macro2::Ident, variant: &proc_macro2::Ident| {
            thunk_fns.push(quote! {
                fn #ident<'__a>(
                    __pool: &'__a ::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
                        ::autumn_web::RuntimeConnection,
                    >,
                    __conn: &'__a mut ::autumn_web::RuntimeConnection,
                    __parent_id: i64,
                    __parent_soft: bool,
                    // Codex round-5-B: the active recursion path (cycle-break) and the
                    // monotonic HANDLED set (soft OR physical), threaded through
                    // separately. #1800 case 1: `__physical` additionally tracks only
                    // physically-removed rows for the diamond revisit-skip.
                    __path: &'__a mut ::std::collections::HashSet<(&'static str, i64)>,
                    __deleted: &'__a mut ::std::collections::HashSet<(&'static str, i64)>,
                    __physical: &'__a mut ::std::collections::HashSet<(&'static str, i64)>,
                ) -> ::autumn_web::repository::RuntimeDependentCascadeFuture<'__a> {
                    ::std::boxed::Box::pin(async move {
                        // Own the child repository inside the async block so the
                        // borrow `__autumn_apply_dependent_on_conn` takes of it stays
                        // valid for the whole (immediately awaited) cascade.
                        let __autumn_child_repo = #child_repo::with_pool_untracked(
                            ::core::clone::Clone::clone(__pool),
                        );
                        __autumn_child_repo
                            .__autumn_apply_dependent_on_conn(
                                __conn,
                                #fk,
                                __parent_id,
                                ::autumn_web::repository::DependentAction::#variant,
                                __parent_soft,
                                __path,
                                __deleted,
                                __physical,
                            )
                            .await
                    })
                }
            });
        };
        emit_thunk(&thunk_ident, &action_variant);
        // #2427: a `destroy` leg also gets a read-only twin, so the parent can
        // probe every `restrict` below it before any hook fires.
        let probe_expr = if action == DependentAction::Destroy {
            let probe_ident = format_ident!("__autumn_dependent_probe_{}", i);
            emit_thunk(&probe_ident, &format_ident!("Probe"));
            quote! { ::core::option::Option::Some(#probe_ident) }
        } else {
            quote! { ::core::option::Option::None }
        };
        spec_entries.push(quote! {
            ::autumn_web::repository::RuntimeDependentSpec {
                fk: #fk,
                action: ::autumn_web::repository::DependentAction::#action_variant,
                cascade: #thunk_ident,
                probe: #probe_expr,
            }
        });
    }

    let dependent_models = emit_dependent_models(model_ident, &deps);
    quote! {
        impl #model_ident {
            /// Runtime dependent-cascade specs consulted by the parent
            /// repository's generated `delete_by_id` (#1738). An inherent shadow
            /// of `AutumnDependents::dependents`; framework plumbing, not a
            /// public API.
            #[doc(hidden)]
            #[must_use]
            pub fn dependents() -> &'static [::autumn_web::repository::RuntimeDependentSpec] {
                #(#thunk_fns)*
                const __AUTUMN_DEPENDENTS: &[::autumn_web::repository::RuntimeDependentSpec] = &[
                    #(#spec_entries),*
                ];
                __AUTUMN_DEPENDENTS
            }
            #dependent_models
        }
    }
}

/// The inherent `DEPENDENT_CASCADE_{k}` consts: the models a delete of
/// `model_ident` also writes, at each depth. A `restrict` leg writes nothing. A
/// `destroy` leg also runs the child's own cascade. A model that cascades into
/// itself adds nothing new. Each level reads only the level below it, so a
/// cascade that loops cannot make the consts depend on each other.
pub(super) fn emit_dependent_models(
    model_ident: &syn::Ident,
    deps: &[&Association],
) -> TokenStream {
    let legs: Vec<CascadeLeg> = deps
        .iter()
        .filter_map(|assoc| {
            let action = assoc.dependent.expect("filtered to Some by the caller");
            if action == DependentAction::Restrict || assoc.target == *model_ident {
                return None;
            }
            let target = assoc.target.to_string();
            let child_repo = format_ident!("Pg{}Repository", assoc.target);
            Some(CascadeLeg {
                model: quote! { #target },
                child: quote! { #child_repo },
                destroy: action == DependentAction::Destroy,
            })
        })
        .collect();
    if legs.is_empty() {
        return quote! {};
    }
    let levels = (0..CASCADE_LEVELS).map(|k| {
        let name = format_ident!("DEPENDENT_CASCADE_{}", k);
        let level = cascade_level(&legs, k);
        quote! {
            #[doc(hidden)]
            pub const #name: ::autumn_web::agent_authority::CascadeLevel = #level;
        }
    });
    let any = any_const(&legs);
    quote! {
        #[doc(hidden)]
        pub const DEPENDENT_CASCADE_ANY: bool = #any;
        #(#levels)*
    }
}

/// Emit the inherent counter-cache items on the model (#1325): the
/// `HAS_COUNTER_CACHES` flag and the `counter_caches()` spec slice the child's
/// generated repository consults to keep each parent's `{child}_count` column
/// current.
///
/// `#[derivation]` legs (#1769) are appended to the SAME slice, after the
/// counter-cache legs, and each also emits an item-level `DerivationDef` static
/// plus its inventory registration. Sharing the slice is what makes a
/// derivation ride every mutation path a counter cache already rides: a counter
/// cache is the unfiltered `count` special case, and its emitted SQL stays
/// byte-identical (`contrib_sql` `"1"`, empty `filter_sql`).
///
/// Only produced when at least one `#[belongs_to(…, counter_cache)]` or
/// `#[derivation]` is declared; otherwise the blanket `AutumnCounterCaches`
/// impl supplies `false` / an empty slice and this emits nothing, so a model
/// without either keeps its exact prior codegen and its repository's mutation
/// paths stay on their existing (transaction-free, where they were) shape.
///
/// Both items are **inherent**, which is what shadows the blanket impl — and
/// which is why the generated repository names them by concrete path
/// (`Comment::counter_caches()`) rather than through a generic bound.
///
/// The parent's table is convention-derived from the target type
/// (`Post` → `posts`), the same assumption the preload codegen already makes for
/// `belongs_to`; the parent's primary key is `id` unless the leg sets
/// `references` or `parent_pk`. The dependent-cascade specs assume `id`. `fk_of` is emitted as a plain `fn` item per leg,
/// which doubles as the type guard: a foreign-key field that is not `i64` /
/// `Option<i64>` fails to coerce to `fn(&Model) -> Option<i64>`.
// One resolution + validation arm per spec field (column, tenant column, the
// foreign key's existence and nullability, the primary key's arity, the filter
// lowering and the summed field's type), so it grows past the line lint as
// counter-cache and derivation options are added.
#[allow(clippy::too_many_lines)]
pub(super) fn emit_counter_caches_impl(
    model_ident: &syn::Ident,
    table_name: &str,
    pk_ident: Option<&syn::Ident>,
    has_deleted_at: bool,
    assocs: &[Association],
    derivations: &[DerivationDecl],
    all_fields: &[&syn::Field],
) -> syn::Result<TokenStream> {
    let cached: Vec<&Association> = assocs
        .iter()
        .filter(|a| a.counter_cache.is_some())
        .collect();
    // The `#[lock_version]` column is a maintained column too: every update
    // increments it as the optimistic-concurrency token, so a derivation
    // adjusting it as an aggregate would break the protocol and the backfill
    // would erase it. Its claim is emitted whether or not this model keeps a
    // counter cache of its own, since the usual shape is a parent that keeps
    // none while a child's derivation names one of its columns (#1769).
    // So is the `tenant_id` field, the framework's tenant discriminator
    // (`#[repository(tenant_scoped)]` filters on it, and every read scope
    // keys off it): a derivation maintaining it would move the parent to
    // another tenant, and on a sharded deployment leave it on the wrong shard.
    // And so is `deleted_at`, the soft-delete marker: a maintained value
    // would hide the parent from every `deleted_at IS NULL` read (on SQLite an
    // integer aggregate simply lands in it; on Postgres the type mismatch
    // fails the write).
    let implicit_claims: Vec<TokenStream> = all_fields
        .iter()
        .filter(|f| has_attr(f, "lock_version") || is_tenant_id_field(f) || is_deleted_at_field(f))
        .filter_map(|field| Some((field, field.ident.as_ref()?)))
        .map(|(field, ident)| {
            // The claim names the *database* column: a field Diesel renames
            // with `#[diesel(column_name = ...)]` stores the token under the
            // physical name, and that is the name a derivation would spell.
            let column = diesel_column_name(field).unwrap_or_else(|| unraw_ident(ident));
            quote! {
                ::autumn_web::reexports::inventory::submit! {
                    ::autumn_web::derivation::CounterCacheClaim {
                        model: ::core::stringify!(#model_ident),
                        child_table: #table_name,
                        parent_table: #table_name,
                        column: #column,
                        direct_sql: false,
                        module_path: ::core::module_path!(),
                    }
                }
            }
        })
        .collect();
    if cached.is_empty() && derivations.is_empty() {
        return Ok(quote! { #(#implicit_claims)* });
    }

    // Every column something in THIS model maintains on its own table by
    // direct SQL: a derivation onto its own table, or a `counter_cache` leg
    // pointing back at it. No derivation may read one of them as a source
    // (see below); the registry repeats the check across models at boot.
    let maintained_here: Vec<(Option<usize>, String, String)> = derivations
        .iter()
        .enumerate()
        .filter(|(_, decl)| derivation_parent_table(decl) == table_name)
        .map(|(index, decl)| {
            (
                Some(index),
                decl.column.clone(),
                "another `#[derivation]` of this model".to_owned(),
            )
        })
        .chain(
            cached
                .iter()
                .filter(|assoc| infer_table_name(&assoc.target) == table_name)
                .map(|assoc| {
                    (
                        None,
                        counter_cache_column(model_ident, assoc)
                            .expect("filtered to a counter-cached association above"),
                        "a `counter_cache` of this model".to_owned(),
                    )
                }),
        )
        .collect();

    // Both declaration kinds share every validation below, so the diagnostics
    // name whichever one the model actually used.
    let feature = if cached.is_empty() {
        "derivation"
    } else {
        "counter_cache"
    };
    let feature_span = cached
        .first()
        .and_then(|assoc| assoc.counter_cache.as_ref())
        .map_or_else(
            || {
                derivations
                    .first()
                    .map_or_else(proc_macro2::Span::call_site, |decl| decl.span)
            },
            |decl| decl.span,
        );

    // A composite key cannot back a counter cache: the maintenance addresses the
    // child by ONE value, so with two `#[id]` fields the decrement would key on
    // whichever rows share the first component and move every one of their
    // parents. Reject rather than silently corrupt (the same call `#[votable]`
    // makes for the same reason).
    let id_fields: Vec<&syn::Ident> = all_fields
        .iter()
        .filter(|f| has_attr(f, "id"))
        .filter_map(|f| f.ident.as_ref())
        .collect();
    if id_fields.len() > 1 {
        let listed = id_fields
            .iter()
            .map(|i| format!("`{i}`"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(syn::Error::new(
            feature_span,
            format!(
                "`{feature}` requires a single primary key: model \
                 `{model_ident}` declares a composite key ({listed}), and the \
                 counter maintenance identifies its child row by one id — the \
                 decrement would key on every row sharing the first component"
            ),
        ));
    }
    let Some(pk_ident) = pk_ident else {
        return Err(syn::Error::new_spanned(
            model_ident,
            format!(
                "`{feature}` requires the child model to have a primary-key \
                 field: the maintenance resolves the parent from the child row \
                 by primary key. Mark one with `#[id]`"
            ),
        ));
    };
    // The unraw name is what `sum(<field>)` is compared against; the column
    // the primary key reaches SQL under is its physical name, which a
    // `#[diesel(column_name = ...)]` on the `#[id]` field may have renamed.
    let pk_field_name = unraw_ident(pk_ident);
    let pk_column = all_fields
        .iter()
        .find(|f| f.ident.as_ref() == Some(pk_ident))
        .and_then(|f| diesel_column_name(f))
        .unwrap_or_else(|| pk_field_name.clone());

    // One shared primary-key extractor: the bulk update path matches a
    // post-update record back to the foreign keys captured for it before the
    // update, and every leg keys off the same child primary key.
    // A soft-deleted child is counted by nobody. The generated `update` does not
    // filter `deleted_at`, so one can still be re-parented — without this the
    // move would decrement a parent that had already dropped the row and
    // increment another for a row that stays deleted.
    let live_body = if has_deleted_at {
        quote! { __autumn_cc_record.deleted_at.is_none() }
    } else {
        quote! { { let _ = __autumn_cc_record; true } }
    };
    let mut fk_fns: Vec<TokenStream> = vec![
        quote! {
            fn __autumn_counter_cache_pk(__autumn_cc_record: &#model_ident) -> i64 {
                __autumn_cc_record.#pk_ident
            }
        },
        quote! {
            fn __autumn_counter_cache_live(__autumn_cc_record: &#model_ident) -> bool {
                #live_body
            }
        },
    ];
    // A counter cache counts rows, so every live row contributes 1. The
    // derivation legs below each get their own contribution fn instead.
    if !cached.is_empty() {
        fk_fns.push(quote! {
            fn __autumn_counter_cache_contrib_one(__autumn_cc_record: &#model_ident) -> i64 {
                let _ = __autumn_cc_record;
                1
            }
        });
    }
    let mut spec_entries: Vec<TokenStream> = Vec::new();
    // One link-time claim per plain counter cache, so the derivation registry
    // can refuse a `#[derivation]` on another model that maintains the same
    // parent column (#1769): the two would double count, and the backfill
    // would then overwrite the counter cache's rows.
    let mut claim_items: Vec<TokenStream> = implicit_claims;
    for (index, assoc) in cached.iter().enumerate() {
        let decl = assoc
            .counter_cache
            .as_ref()
            .expect("filtered to Some above");
        let column = counter_cache_column(model_ident, assoc)
            .expect("filtered to a counter-cached association above");
        // Explicit opt-in (`counter_cache_tenant = "<column>"`): the author is
        // asserting the PARENT carries this column. Inferring it from the child
        // would break every tenant-scoped child hanging off a global parent with
        // a hard `column does not exist`, and this macro cannot see the parent's
        // fields to check.
        let tenant_column = decl.tenant_column.as_deref().map_or_else(
            || quote! { ::core::option::Option::None },
            |tenant| quote! { ::core::option::Option::Some(#tenant) },
        );
        // The tenant as text, when the child carries the column as a field the
        // maintenance can read: then a child moved between tenants takes its
        // contribution off the old parent under the old tenant.
        let tenant_of = decl
            .tenant_column
            .as_deref()
            .and_then(|tenant| {
                all_fields
                    .iter()
                    .find(|f| f.ident.as_ref().is_some_and(|i| unraw_ident(i) == tenant))
            })
            .and_then(|field| tenant_text_body(field))
            .map_or_else(
                || quote! { ::core::option::Option::None },
                |body| {
                    let tenant_fn = format_ident!("__autumn_counter_cache_tenant_{index}");
                    fk_fns.push(quote! {
                        fn #tenant_fn(
                            __autumn_cc_record: &#model_ident,
                        ) -> ::core::option::Option<::std::string::String> {
                            #body
                        }
                    });
                    quote! { ::core::option::Option::Some(#tenant_fn) }
                },
            );
        let parent_table = infer_table_name(&assoc.target);
        let fk = &assoc.fk;
        // The parent's physical primary-key column (#2662): the explicit
        // `parent_pk = "<column>"` override, else the `"id"` default. `#[model]`
        // on the child cannot see the parent's `#[id]` field or its
        // `#[diesel(column_name)]`, so the override is the only way to name a
        // differently-keyed parent — without it the maintenance SQL would
        // address a column that does not exist.
        let parent_pk = decl.parent_pk.as_deref().unwrap_or("id");
        // The same guard `#[derivation]` applies: a counter on the parent's
        // primary key would run `SET <pk> = <pk> + 1 WHERE <pk> = …`,
        // rewriting the parent's identity on every child mutation.
        if column == parent_pk {
            return Err(syn::Error::new(
                decl.span,
                format!(
                    "`counter_cache` cannot maintain `{parent_table}.{parent_pk}`: that is \
                     the parent's primary key, and a maintained value would rewrite the \
                     parent's identity. Name a dedicated counter column"
                ),
            ));
        }
        let fk_ident = format_ident!("{fk}");

        // The foreign key has to be a real field: without this check the
        // generated `fn` would fail with a bare "no field `post_id`" pointing
        // into macro-expanded code instead of at the attribute.
        let fk_field = all_fields
            .iter()
            .find(|f| f.ident.as_ref().is_some_and(|i| i == fk));
        let Some(fk_field) = fk_field else {
            return Err(syn::Error::new(
                decl.span,
                format!(
                    "`counter_cache` foreign key `{fk}` is not a field of model \
                     `{model_ident}`; add it, or name the right column with \
                     `#[belongs_to({}, fk = <column>, counter_cache)]`",
                    assoc.target
                ),
            ));
        };
        // A nullable foreign key yields the field as-is; a non-null one is
        // wrapped, so both shapes satisfy `fn(&M) -> Option<i64>` and an
        // unparented child is a no-op rather than a `WHERE id = NULL`.
        // `option_inner_type` matches the LAST path segment, so every spelling
        // of the type (`Option<i64>`, `std::option::Option<i64>`,
        // `::core::option::Option<i64>`) takes the same arm — a token-text
        // prefix check would send the qualified spellings down the wrapping arm
        // and fail with a type error inside macro-expanded code.
        let fk_expr = if option_inner(&fk_field.ty).is_some() {
            quote! { __autumn_cc_record.#fk_ident }
        } else {
            quote! { ::core::option::Option::Some(__autumn_cc_record.#fk_ident) }
        };
        let fk_fn = format_ident!("__autumn_counter_cache_fk_{index}");
        fk_fns.push(quote! {
            fn #fk_fn(__autumn_cc_record: &#model_ident) -> ::core::option::Option<i64> {
                #fk_expr
            }
        });
        spec_entries.push(quote! {
            ::autumn_web::repository::CounterCacheSpec {
                child_table: #table_name,
                child_pk: #pk_column,
                child_soft_delete: #has_deleted_at,
                fk_column: #fk,
                parent_table: #parent_table,
                parent_pk: #parent_pk,
                counter_column: #column,
                fk_of: #fk_fn,
                pk_of: __autumn_counter_cache_pk,
                live_of: __autumn_counter_cache_live,
                tenant_column: #tenant_column,
                tenant_of: #tenant_of,
                contrib_of: __autumn_counter_cache_contrib_one,
                contrib_sql: "1",
                filter_sql: "",
                derivation: ::core::option::Option::None,
            }
        });
        // Submitted as a literal rather than through a named `static`: the
        // claim is all `&'static str`, so it is const-constructible in place,
        // and a name would have to be unique across every model in a module.
        claim_items.push(quote! {
            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::derivation::CounterCacheClaim {
                    model: ::core::stringify!(#model_ident),
                    child_table: #table_name,
                    parent_table: #parent_table,
                    column: #column,
                    direct_sql: true,
                    module_path: ::core::module_path!(),
                }
            }
        });
    }

    // ── Derivation legs (#1769) ───────────────────────────────────────────
    // Appended to the SAME spec slice, after the counter-cache legs: the
    // repository dispatch is shared, so a derivation rides every mutation path
    // a counter cache already rides.
    let filter_fields = filter_field_map(all_fields);
    let mut derivation_items: Vec<TokenStream> = Vec::new();
    for (index, decl) in derivations.iter().enumerate() {
        let column = &decl.column;
        let parent_table = derivation_parent_table(decl);
        // The parent primary key is `parent_pk` (default `id`, see below), and
        // a derivation maintaining it would rewrite the parent's identity on
        // the first qualifying mutation. Compared against the EFFECTIVE key: an
        // override moves the forbidden column with it (#2662).
        let pk_leg_fk = derivation_fk(model_ident, decl, assocs)?;
        let derived_pk = derivation_parent_pk(decl, assocs, &pk_leg_fk)?;
        let effective_parent_pk = derived_pk.as_deref().unwrap_or("id");
        if column == effective_parent_pk {
            return Err(syn::Error::new(
                decl.span,
                format!(
                    "`#[derivation]` cannot maintain `{parent_table}.{effective_parent_pk}`: \
                     that is the parent's primary key, and a maintained value would \
                     rewrite the parent's identity. Name a dedicated aggregate column"
                ),
            ));
        }
        // `tenant_id` is the framework's tenant discriminator on every model
        // that has it (see `is_tenant_id_field`), so a maintained value would
        // move the parent to another tenant. The parent's own claim catches
        // this at boot as well; this is the earlier, clearer diagnostic.
        if column == "tenant_id" {
            return Err(syn::Error::new(
                decl.span,
                format!(
                    "`#[derivation]` cannot maintain `{parent_table}.tenant_id`: that is the \
                     parent's tenant discriminator, and a maintained value would move the \
                     parent to another tenant. Name a dedicated aggregate column"
                ),
            ));
        }
        // `deleted_at` is the soft-delete marker wherever it appears: any
        // non-NULL value hides the row from every soft-deleting read.
        if column == "deleted_at" {
            return Err(syn::Error::new(
                decl.span,
                format!(
                    "`#[derivation]` cannot maintain `{parent_table}.deleted_at`: that is the \
                     parent's soft-delete marker, and any maintained value (a zero \
                     included) would hide the parent from every `deleted_at IS NULL` \
                     read. Name a dedicated aggregate column"
                ),
            ));
        }
        let self_referential = parent_table == table_name;
        let fk = derivation_fk(model_ident, decl, assocs)?;
        let Some(fk_field) = all_fields
            .iter()
            .find(|f| f.ident.as_ref().is_some_and(|i| unraw_ident(i) == fk))
        else {
            return Err(syn::Error::new(
                decl.span,
                format!(
                    "`#[derivation]` foreign key `{fk}` is not a field of model \
                     `{model_ident}`; add it, or name the right column with \
                     `fk = <column>`"
                ),
            ));
        };
        // `fk` names the Rust field; the column it reaches SQL under is the
        // physical one, which `#[diesel(column_name = ...)]` may have renamed.
        let fk_column = diesel_column_name(fk_field).unwrap_or_else(|| fk.clone());
        // The grouping key and the tenant discriminator are read by every
        // aggregate as well, `transform` and `filter` aside, so onto its own
        // table a derivation must not maintain either: the parent-side update
        // would re-parent (or re-tenant) the row without the repository hook
        // that carries the contribution off the old parent.
        if self_referential {
            let implicit = if *column == fk_column {
                Some("foreign key")
            } else if decl.tenant_column.as_deref() == Some(column.as_str()) {
                Some("tenant column")
            } else {
                None
            };
            if let Some(role) = implicit {
                return Err(syn::Error::new(
                    decl.span,
                    format!(
                        "`#[derivation]` onto its own table cannot maintain its {role}: \
                         `{column}` groups the contributions, and the parent-side update \
                         runs no repository hook, so a maintained value would re-parent \
                         the row without carrying its contribution off the old parent. \
                         Maintain a dedicated aggregate column"
                    ),
                ));
            }
        }
        // A derivation onto its own table must not read the column it writes:
        // the parent-side UPDATE runs no repository hook, so a node's new
        // aggregate would change its own contribution (or its eligibility)
        // toward its parent without that parent ever hearing about it.
        // What this derivation reads off the child row: the summed field, the
        // filter's fields, and the two every aggregate reads implicitly, the
        // grouping key and the tenant column.
        let reads = |source: &str| {
            let summed = match &decl.transform {
                DerivationTransform::Sum { field, .. } => field == source,
                DerivationTransform::Count => false,
            };
            summed
                || decl
                    .filter
                    .as_ref()
                    .is_some_and(|expr| expr_mentions_field(expr, source))
                || fk_column == source
                || decl.tenant_column.as_deref() == Some(source)
        };
        if self_referential && reads(column) {
            return Err(syn::Error::new(
                decl.span,
                format!(
                    "`#[derivation]` onto its own table cannot read the column it \
                     maintains: `{column}` is both the maintained column and a \
                     source of the contribution (in `transform` or `filter`), and \
                     the parent-side update runs no repository hook, so a row's new \
                     aggregate would change what it contributes to its own parent \
                     without that parent being maintained. Read another column, or \
                     maintain another one"
                ),
            ));
        }
        // The same hole one level over: a source that something else in this
        // model maintains on this table moves under direct SQL, and the
        // contribution built from it changes with no delta carrying the change
        // up. A comment's `child_score` moves; the post's `sum(child_score)`
        // never hears of it.
        if let Some((_, source, by)) = maintained_here
            .iter()
            .find(|(owner, source, _)| *owner != Some(index) && reads(source))
        {
            return Err(syn::Error::new(
                decl.span,
                format!(
                    "`#[derivation]` cannot read `{source}` as a source (summed, filtered \
                     on, grouped by, or scoped by): {by} maintains `{table_name}.{source}` \
                     by direct SQL, which runs no repository hook, so this contribution \
                     would change without the delta that carries it up. Read a column \
                     nothing maintains, or maintain the aggregate one level at a time"
                ),
            ));
        }
        // Read through the field's own ident, which keeps a raw-identifier
        // spelling (`r#type`) that the column name (`type`) has dropped.
        let fk_ident = fk_field
            .ident
            .as_ref()
            .expect("matched a named field above");
        // Same wrapping rule as a counter cache: a nullable foreign key
        // forwards as-is so an unparented child moves nothing, and the emitted
        // `fn` signature is what enforces `i64`.
        let fk_expr = if option_inner(&fk_field.ty).is_some() {
            quote! { __autumn_cc_record.#fk_ident }
        } else {
            quote! { ::core::option::Option::Some(__autumn_cc_record.#fk_ident) }
        };
        let fk_fn = format_ident!("__autumn_derivation_fk_{index}");
        fk_fns.push(quote! {
            fn #fk_fn(__autumn_cc_record: &#model_ident) -> ::core::option::Option<i64> {
                #fk_expr
            }
        });

        // Unlike `counter_cache_tenant`, a derivation's tenant column is read
        // from the CHILD row (`child.tenant`), so the macro can check it.
        let tenant_of = if let Some(tenant) = decl.tenant_column.as_deref() {
            let Some(tenant_field) = all_fields
                .iter()
                .find(|f| f.ident.as_ref().is_some_and(|i| unraw_ident(i) == tenant))
            else {
                return Err(syn::Error::new(
                    decl.span,
                    format!(
                        "`#[derivation]` tenant column `{tenant}` is not a \
                         field of model `{model_ident}`: the maintenance \
                         scopes its statements by `{table_name}.{tenant}`, so \
                         it must be a column of the child"
                    ),
                ));
            };
            // The name is spliced into SQL as the physical column of both
            // tables, so a Rust field that is not the column's name would scope
            // every statement by a column the child table does not have — and
            // naming the database column instead fails the lookup above.
            if field_has_diesel_column_name(tenant_field) {
                return Err(syn::Error::new(
                    decl.span,
                    format!(
                        "`#[derivation]` tenant column `{tenant}` names a field \
                         carrying `#[diesel(column_name = ...)]`: the \
                         maintenance scopes its statements by \
                         `{table_name}.{tenant}` and by the same column of the \
                         parent, spelled after the Rust field, so a renamed \
                         database column would be spliced under a name the \
                         tables do not have. Name the Rust field after the \
                         column instead"
                    ),
                ));
            }
            // The maintenance reads the tenant off the record as text and
            // compares it with the database's `CAST(... AS TEXT)` of the
            // pre-update row, so the two spellings have to agree: integers
            // and strings do, anything else does not.
            let Some(body) = tenant_text_body(tenant_field) else {
                return Err(syn::Error::new(
                    decl.span,
                    format!(
                        "`#[derivation]` tenant column `{tenant}` must be an integer \
                         or `String` field (or an `Option` of one): the maintenance \
                         reads it as text to tell a child moved between tenants from \
                         one that stayed"
                    ),
                ));
            };
            let tenant_fn = format_ident!("__autumn_derivation_tenant_{index}");
            fk_fns.push(quote! {
                fn #tenant_fn(
                    __autumn_cc_record: &#model_ident,
                ) -> ::core::option::Option<::std::string::String> {
                    #body
                }
            });
            quote! { ::core::option::Option::Some(#tenant_fn) }
        } else {
            quote! { ::core::option::Option::None }
        };

        let lowered = decl
            .filter
            .as_ref()
            .map(|expr| lower_filter(expr, model_ident, &filter_fields))
            .transpose()?;
        // The leading ` AND ` is included so every statement builder can
        // concatenate the fragment without knowing whether it is empty.
        let filter_sql = lowered
            .as_ref()
            .map_or_else(String::new, |l| format!(" AND ({})", l.sql));
        let filter_src = decl
            .filter
            .as_ref()
            .map_or_else(String::new, |expr| expr.to_token_stream().to_string());

        let (contrib_expr, contrib_sql) = match &decl.transform {
            DerivationTransform::Count => (quote! { 1 }, "1".to_owned()),
            DerivationTransform::Sum { field, span } => {
                let Some(sum_field) = all_fields
                    .iter()
                    .find(|f| f.ident.as_ref().is_some_and(|i| unraw_ident(i) == *field))
                else {
                    return Err(syn::Error::new(
                        *span,
                        format!(
                            "`sum({field})` names `{field}`, which is not a \
                             field of model `{model_ident}`"
                        ),
                    ));
                };
                // The two columns that are never data to aggregate: the child's
                // own id, and the parent id the derivation groups by.
                if *field == pk_field_name {
                    return Err(syn::Error::new(
                        *span,
                        format!(
                            "`sum({field})` sums the primary key of model \
                             `{model_ident}`: the total would be a sum of row \
                             ids, not of the child's data. Sum a value column, \
                             or use `transform = count`"
                        ),
                    ));
                }
                if *field == fk {
                    return Err(syn::Error::new(
                        *span,
                        format!(
                            "`sum({field})` sums the foreign key this \
                             derivation groups by: every qualifying row carries \
                             the same parent id, so the total would be that id \
                             times the row count. Use `transform = count`"
                        ),
                    ));
                }
                if option_inner(&sum_field.ty).is_some() || !is_sum_integer_type(&sum_field.ty) {
                    return Err(syn::Error::new(
                        *span,
                        format!(
                            "`sum({field})` requires a non-nullable integer \
                             field: `{field}` must be `i8`, `i16`, `i32` or \
                             `i64`. A nullable or floating-point sum would make \
                             the Rust and SQL lowerings of one derivation \
                             disagree"
                        ),
                    ));
                }
                if field_has_diesel_column_name(sum_field) {
                    return Err(syn::Error::new(
                        *span,
                        format!(
                            "`sum({field})` names a field carrying \
                             `#[diesel(column_name = ...)]`: the contribution \
                             SQL names the column after the Rust field, so a \
                             renamed database column would be spliced under a \
                             name the table does not have. Name the Rust field \
                             after the column instead"
                        ),
                    ));
                }
                // Read through the field's own ident, which keeps a raw
                // prefix the column name has dropped.
                let sum_ident = sum_field
                    .ident
                    .as_ref()
                    .expect("matched a named field above");
                // An `i64` field needs no widening; `i64::from` covers the
                // narrower widths.
                let read = if is_i64_type(&sum_field.ty) {
                    quote! { __r.#sum_ident }
                } else {
                    quote! { i64::from(__r.#sum_ident) }
                };
                (read, format!("{{c}}.\"{field}\""))
            }
        };
        let contrib_fn = format_ident!("__autumn_derivation_contrib_{index}");
        let contrib_body = match (lowered.as_ref(), &decl.transform) {
            (Some(filter), _) => {
                let predicate = &filter.rust;
                quote! { if #predicate { #contrib_expr } else { 0 } }
            }
            // An unfiltered count never reads the record.
            (None, DerivationTransform::Count) => quote! { let _ = __r; #contrib_expr },
            (None, DerivationTransform::Sum { .. }) => quote! { #contrib_expr },
        };
        fk_fns.push(quote! {
            fn #contrib_fn(__r: &#model_ident) -> i64 {
                #contrib_body
            }
        });

        let tenant_column = decl.tenant_column.as_deref().map_or_else(
            || quote! { ::core::option::Option::None },
            |tenant| quote! { ::core::option::Option::Some(#tenant) },
        );
        let name = derivation_name(decl, &parent_table);
        let transform_src = decl.transform.as_source();
        let def_ident = format_ident!("__AUTUMN_DERIVATION_{}_{}", model_ident, index);
        let target = &decl.target;
        // The parent's physical primary-key column (#2662): the explicit
        // `parent_pk = "<column>"` override, else the `"id"` default — the
        // same visibility story as `parent_table`'s override above.
        let pk_leg_fk = derivation_fk(model_ident, decl, assocs)?;
        let derived_pk = derivation_parent_pk(decl, assocs, &pk_leg_fk)?;
        let parent_pk = derived_pk.as_deref().unwrap_or("id");
        derivation_items.push(quote! {
            /// The parent type is otherwise never named in the expansion: the
            /// parent table is a string and the maintenance is SQL. This makes
            /// a typo in `#[derivation(Psot, ...)]` a compile error.
            const _: ::core::marker::PhantomData<#target> =
                ::core::marker::PhantomData;

            /// Registered definition of one `#[derivation]` on this model
            /// (#1769): framework plumbing, not a public API.
            #[doc(hidden)]
            #[allow(non_upper_case_globals)]
            pub static #def_ident: ::autumn_web::derivation::DerivationDef =
                ::autumn_web::derivation::DerivationDef {
                    name: #name,
                    model: ::core::stringify!(#model_ident),
                    child_table: #table_name,
                    child_pk: #pk_column,
                    child_soft_delete: #has_deleted_at,
                    fk_column: #fk_column,
                    parent_table: #parent_table,
                    parent_pk: #parent_pk,
                    column: #column,
                    transform: #transform_src,
                    filter: #filter_src,
                    filter_sql: #filter_sql,
                    contrib_sql: #contrib_sql,
                    tenant_column: #tenant_column,
                    module_path: ::core::module_path!(),
                    file: ::core::file!(),
                    line: ::core::line!(),
                };

            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::derivation::DerivationDescriptor { def: &#def_ident }
            }
        });
        spec_entries.push(quote! {
            ::autumn_web::repository::CounterCacheSpec {
                child_table: #table_name,
                child_pk: #pk_column,
                child_soft_delete: #has_deleted_at,
                fk_column: #fk_column,
                parent_table: #parent_table,
                parent_pk: #parent_pk,
                counter_column: #column,
                fk_of: #fk_fn,
                pk_of: __autumn_counter_cache_pk,
                live_of: __autumn_counter_cache_live,
                tenant_column: #tenant_column,
                tenant_of: #tenant_of,
                contrib_of: #contrib_fn,
                contrib_sql: #contrib_sql,
                filter_sql: #filter_sql,
                derivation: ::core::option::Option::Some(&#def_ident),
            }
        });
    }

    Ok(quote! {
        #(#claim_items)*
        #(#derivation_items)*

        impl #model_ident {
            /// Whether this model maintains any counter cache (#1325) or
            /// derivation (#1769). An inherent shadow of
            /// `AutumnCounterCaches::HAS_COUNTER_CACHES`; framework plumbing,
            /// not a public API.
            #[doc(hidden)]
            pub const HAS_COUNTER_CACHES: bool = true;

            /// Runtime counter-cache specs consulted by this model's generated
            /// repository (#1325), with the model's derivations (#1769)
            /// appended. An inherent shadow of
            /// `AutumnCounterCaches::counter_caches`; framework plumbing, not a
            /// public API.
            #[doc(hidden)]
            #[must_use]
            pub fn counter_caches()
                -> &'static [::autumn_web::repository::CounterCacheSpec<#model_ident>]
            {
                #(#fk_fns)*
                const __AUTUMN_COUNTER_CACHES:
                    &[::autumn_web::repository::CounterCacheSpec<#model_ident>] = &[
                        #(#spec_entries),*
                    ];
                __AUTUMN_COUNTER_CACHES
            }
        }
    })
}
