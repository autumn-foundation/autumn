//! The `#[model]` expansion.

use proc_macro2::TokenStream;
use quote::{ToTokens as _, format_ident, quote};
use syn::{DeriveInput, Field, LitStr};

use crate::commentable::{emit_commentable_items, is_commentable_attr, resolve_commentable};
use autumn_macros_support::naming::infer_table_name;
use autumn_macros_support::patch::patch_serde_attr;
use autumn_macros_support::schema::{
    CompanionStruct, SerdeSide, emit_companion_schema_fn_body, emit_request_schema_fn_body,
    emit_schema_fn_body_full, field_has_skip_serializing_if, field_is_collaborative,
    field_is_translatable, has_attr, has_serde_default, is_option_type, schema_property_name,
    serde_bare_word, serde_rename_all_rule_for, serde_rename_all_serialize_rule, serde_valued_key,
    type_name_str,
};

use super::args::{parse_attr_args, validate_field_schema_markers, validate_model_renamed_from};
use super::association_emit::{
    emit_counter_caches_impl, emit_dependents_impl, is_association_attr,
};
use super::association_items::emit_association_items;
use super::associations::resolve_associations;
use super::classified::{
    classified_marker_ident, encrypted_wrapper_path, field_is_classified, redacting_debug_impl,
    validate_classified_field, validate_encrypted_field,
};
use super::collaborative::{
    emit_collaborative_items, validate_collaborative_field, validate_translatable_field,
};
use super::columns::{
    classified_compat_version, column_ident, emit_column_consts, emit_translatable_items,
    physical_column, physical_pk_column, primary_key_field, string_tenant_id_deprecation,
    unraw_ident,
};
use super::confidential::{
    EncryptedMode, blind_index_column, parse_field_confidential, parse_field_encrypted,
    parse_field_encrypted_mode, validate_confidential_field,
};
use super::derivation::{derivation_parent_table, is_derivation_attr, resolve_derivations};
use super::factory::{excluded_from_new, fake_expr_for_field, validate_factory_assoc_attrs};
use super::field_attrs::{
    field_already_skips_serialization, field_hidden_from_json, field_is_private, is_diesel_option,
    user_attrs, validate_attrs, validate_attrs_for_patch,
};
use super::form::{
    datetime_local_serde_attr, emit_form_model_impl, pascal_case, widen_decimals_tokens,
};
use super::normalize::{
    Normalizer, emit_normalize_expr, field_has_normalize, parse_field_normalize,
    validate_normalize_field,
};
use super::searchable::{
    FieldSearchable, is_tenant_id_shaped, parse_field_searchable, parse_model_searchable_lang,
    parse_model_shard_key,
};
use super::serde_adapters::{
    SerdeAdapterMode, SerdeDefaultKind, commit_hook_missing_field_default_expr, factory_assoc_type,
    has_hook_serde_adapter, hook_serde_adapter_attrs, serde_default_kind, ty_last_ident,
};
use super::serde_attrs::{
    attrs_have_serde_container_default, attrs_have_serde_rename_all,
    attrs_have_serde_shape_conversion, serde_key_display,
};
use super::state_machine::{emit_state_machine_impl, parse_state_machine_spec};
use super::time_fields::{
    field_decimal_shape, option_inner_type, time_column, time_column_diesel_attr,
    validate_time_field,
};
use super::votable::{is_votable_attr, resolve_votable};
use super::votable_items::emit_votable_items;

/// The ident of a `#[model]` field. `model_macro` rejects a struct without
/// named fields before any field reaches the expansion.
const fn named(field: &Field) -> &syn::Ident {
    field
        .ident
        .as_ref()
        .expect("#[model] accepts only named fields")
}

#[allow(clippy::too_many_lines)]
#[allow(clippy::cognitive_complexity)]
pub fn model_macro(attr: TokenStream, item: TokenStream) -> TokenStream {
    let input: DeriveInput = match syn::parse2(item) {
        Ok(input) => input,
        Err(err) => return err.to_compile_error(),
    };

    let syn::Data::Struct(syn::DataStruct {
        fields: syn::Fields::Named(ref fields),
        ..
    }) = input.data
    else {
        return syn::Error::new_spanned(
            &input.ident,
            "#[model] can only be applied to structs with named fields",
        )
        .to_compile_error();
    };

    let (table_name, column_consts_enabled) = match parse_attr_args(attr) {
        Ok(model_args) => (
            model_args
                .table
                .unwrap_or_else(|| infer_table_name(&input.ident)),
            model_args.column_consts,
        ),
        Err(err) => return err.to_compile_error(),
    };

    let table_ident = syn::Ident::new(&table_name, input.ident.span());
    let name = &input.ident;
    let vis = &input.vis;
    let outer_attrs = &input.attrs;

    let searchable_lang = match parse_model_searchable_lang(outer_attrs) {
        Ok(lang) => lang,
        Err(err) => return err.to_compile_error(),
    };
    let is_searchable = searchable_lang.is_some();
    let search_language = searchable_lang.unwrap_or_else(|| "simple".to_string());

    let shard_key_field = match parse_model_shard_key(outer_attrs) {
        Ok(key) => key,
        Err(err) => return err.to_compile_error(),
    };

    let associations = match resolve_associations(name, outer_attrs) {
        Ok(assocs) => assocs,
        Err(err) => return err.to_compile_error(),
    };
    let pk_rust_field = primary_key_field(fields.named.iter())
        .and_then(|f| f.ident.clone())
        .unwrap_or_else(|| format_ident!("id"));
    let association_items =
        emit_association_items(name, &table_ident, &pk_rust_field, vis, &associations);
    let dependents_impl = emit_dependents_impl(name, &associations);

    // `#[derivation(Parent, column = "...", ...)]` (#1769). Parsed here beside
    // the associations, because the default foreign key comes from the
    // `#[belongs_to]` leg targeting the same parent. The filter is lowered
    // below, once `all_fields` is known.
    let derivations = match resolve_derivations(name, outer_attrs, &associations) {
        Ok(decls) => decls,
        Err(err) => return err.to_compile_error(),
    };

    // `#[votable(by = ..., ...)]` (#1362). Resolved here next to the
    // associations; emitted below, once `all_fields` is known (the aggregate
    // column must name a real field, and the soft-delete guard is emitted only
    // when the model has a `deleted_at`).
    let votable = match resolve_votable(name, outer_attrs) {
        Ok(spec) => spec,
        Err(err) => return err.to_compile_error(),
    };

    // `#[commentable(by = ..., ...)]` (#1367) — the polymorphic association
    // kind. Resolved here beside `#[votable]`; emitted below, once `all_fields`
    // is known (the counter column must name a real `i64` field, and the
    // parent's soft-delete / tenant columns are projected into the spec).
    let commentable = match resolve_commentable(name, outer_attrs) {
        Ok(spec) => spec,
        Err(err) => return err.to_compile_error(),
    };

    // ── Architecture-graph relation tables (#1747) ───────────────────────
    // The edge tables this model's declared relations write. `#[votable]` and
    // `#[commentable]` generate methods on the model's *repository*, so a route
    // holding that repository reaches these tables without ever naming them.
    // Sorted and deduplicated so the emitted graph is byte-deterministic.
    let mut graph_relation_tables: Vec<String> = Vec::new();
    if let Some(spec) = votable.as_ref() {
        graph_relation_tables.push(spec.table.clone());
    }
    if let Some(spec) = commentable.as_ref() {
        graph_relation_tables.push(spec.table.clone());
    }
    // A `#[derivation]` writes the parent's table from the child's repository,
    // so the parent is reached without ever being named in a route.
    for decl in &derivations {
        graph_relation_tables.push(derivation_parent_table(decl));
    }
    graph_relation_tables.sort();
    graph_relation_tables.dedup();
    let graph_relations = if graph_relation_tables.is_empty() {
        quote! { &[] }
    } else {
        let tables = graph_relation_tables.iter().map(String::as_str);
        quote! { &[#(#tables),*] }
    };
    let graph_crate_version = autumn_macros_support::graph::crate_version();

    let filtered_outer_attrs: Vec<&syn::Attribute> = outer_attrs
        .iter()
        .filter(|a| {
            !a.path().is_ident("searchable")
                && !is_association_attr(a)
                && !is_votable_attr(a)
                && !is_commentable_attr(a)
                && !is_derivation_attr(a)
                && !a.path().is_ident("shard_key")
                // #1975: a declarative-schema hint, not a Diesel attribute.
                && !a.path().is_ident("renamed_from")
        })
        .collect();

    let string_tenant_deprecation = string_tenant_id_deprecation(outer_attrs, &fields.named);

    let new_name = format_ident!("New{name}");
    let update_name = format_ident!("Update{name}");
    let changeset_name = format_ident!("__{}Changeset", name);

    // Classify fields
    let all_fields: Vec<&Field> = fields.named.iter().collect();

    // Validate the declarative-schema field markers (#1975) before any codegen,
    // so a malformed `#[unique]` / `#[references(...)]` yields a single clean
    // compile error rather than a cascade of downstream failures.
    for field in &all_fields {
        if let Err(err) = validate_field_schema_markers(field) {
            return err.to_compile_error();
        }
    }
    if let Err(err) = validate_model_renamed_from(outer_attrs) {
        return err.to_compile_error();
    }

    // Validate that the declared shard_key names an existing field (or "id").
    if let Some(ref key) = shard_key_field {
        let field_exists = key == "id"
            || all_fields
                .iter()
                .any(|f| f.ident.as_ref().is_some_and(|i| i == key));
        if !field_exists {
            let attr = outer_attrs
                .iter()
                .find(|a| a.path().is_ident("shard_key"))
                .expect("attribute was parsed above");
            return syn::Error::new_spanned(
                attr,
                format!("shard_key field `{key}` not found on model"),
            )
            .to_compile_error();
        }
    }

    // Validate that `#[votable]`'s aggregate column names an existing field of
    // the right type, mirroring the shard_key check above. Without the
    // existence check the hidden edge module declares the column regardless and
    // the mistake only surfaces as a runtime `42703 column "score" does not
    // exist` on the very first reaction; without the type check the column is
    // projected as `Int8` and a real `i32`/`Option<i64>` field only fails as an
    // opaque Diesel trait-resolution wall inside the generated `react()`.
    let votable_items = match votable {
        None => TokenStream::new(),
        Some(ref spec) => {
            let aggregate_field = all_fields
                .iter()
                .find(|f| f.ident.as_ref().is_some_and(|i| i == &spec.column));
            let Some(aggregate_field) = aggregate_field else {
                let attr = outer_attrs
                    .iter()
                    .find(|a| is_votable_attr(a))
                    .expect("attribute was parsed above");
                return syn::Error::new_spanned(
                    attr,
                    format!(
                        "votable aggregate column `{}` not found on model `{name}`; \
                         add the field (e.g. `pub {}: i64`) or override it with \
                         `#[votable(..., column = <field>)]`",
                        spec.column, spec.column,
                    ),
                )
                .to_compile_error();
            };
            // The aggregate is `SUM(value)` or `COUNT(*)`, both `BIGINT`, and the
            // generated `Reaction::aggregate` is `i64`, so anything else is a schema
            // mismatch rather than a convenience to coerce. Two layers (PR #2177
            // review): a directed error here for the spellings that are definitely
            // wrong — a bare non-`i64` primitive, an `Option` — and a generated `const`
            // type guard (`emit_votable_items`) for everything else. So
            // `std::primitive::i64` and aliases that really are `i64` compile, while a
            // wrong alias fails at the guard rather than at runtime.
            let aggregate_ty = aggregate_field.ty.to_token_stream().to_string();
            let definitely_not_i64: &[&str] = &[
                "i8", "i16", "i32", "i128", "u8", "u16", "u32", "u64", "u128", "usize", "isize",
                "f32", "f64", "bool", "String",
            ];
            if definitely_not_i64.contains(&aggregate_ty.as_str())
                || aggregate_ty.starts_with("Option <")
            {
                return syn::Error::new_spanned(
                    &aggregate_field.ty,
                    format!(
                        "votable aggregate column `{}` on model `{name}` must be \
                         `i64` (BIGINT), found `{aggregate_ty}`; the aggregate is \
                         `SUM(value)` / `COUNT(*)` and is written back as an \
                         `i64` — widen the column and the field",
                        spec.column,
                    ),
                )
                .to_compile_error();
            }
            let has_deleted_at = all_fields
                .iter()
                .any(|f| f.ident.as_ref().is_some_and(|i| i == "deleted_at"));
            // Same field-presence precedent as `deleted_at`: the column has to
            // exist for S1/S5 to filter on it. Whether it is actually *applied*
            // is the repository's call, resolved at runtime through
            // `M2mConnSource::__autumn_m2m_tenant_scope()`.
            let has_tenant_id = all_fields
                .iter()
                .any(|f| f.ident.as_ref().is_some_and(|i| i == "tenant_id"));
            // A composite key cannot back a reaction: `react(target_id)`
            // identifies the target by ONE value, so with two `#[id]` fields
            // S1 would lock whichever rows share the first component and S5
            // would update all of them. Reject rather than silently keying on
            // the first component (PR #2177 review).
            let id_fields: Vec<&syn::Ident> = all_fields
                .iter()
                .filter(|f| has_attr(f, "id"))
                .filter_map(|f| f.ident.as_ref())
                .collect();
            if id_fields.len() > 1 {
                let attr = outer_attrs
                    .iter()
                    .find(|a| is_votable_attr(a))
                    .expect("attribute was parsed above");
                let listed = id_fields
                    .iter()
                    .map(|i| format!("`{i}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return syn::Error::new_spanned(
                    attr,
                    format!(
                        "`#[votable]` requires a single `i64` primary key: model \
                         `{name}` declares a composite key ({listed}), and \
                         `react(reactor_id, target_id)` identifies its target by \
                         one id — the edge table and the aggregate UPDATE cannot \
                         address a composite-keyed row"
                    ),
                )
                .to_compile_error();
            }
            let pk_field = all_fields.iter().find(|f| has_attr(f, "id")).or_else(|| {
                all_fields.iter().find(|f| match &f.ty {
                    syn::Type::Path(tp) => tp.path.is_ident("i32") || tp.path.is_ident("i64"),
                    _ => false,
                })
            });
            let pk_ident = pk_field.and_then(|f| f.ident.as_ref());
            // The `table!` projection and the `WHERE` filters address the
            // physical column, which a `#[diesel(column_name)]` on the `#[id]`
            // field may have renamed away from the Rust field name (#2662).
            let pk_column = physical_pk_column(pk_field.copied());
            emit_votable_items(
                name,
                &table_ident,
                vis,
                spec,
                has_deleted_at,
                has_tenant_id,
                pk_ident,
                &pk_column,
            )
        }
    };

    // ── Polymorphic comments (#[commentable], #1367) ────────────────────────
    // Validated on the same terms as `#[votable]`'s aggregate column: the
    // maintained counter must name a real `i64` field, or the mistake only
    // surfaces as a runtime `42703 column "comment_count" does not exist` on
    // the very first comment.
    let commentable_items = match commentable {
        None => TokenStream::new(),
        Some(ref spec) => {
            if let Some(counter_column) = spec.counter_column.as_deref() {
                let counter_field = all_fields
                    .iter()
                    .find(|f| f.ident.as_ref().is_some_and(|i| i == counter_column));
                let Some(counter_field) = counter_field else {
                    return syn::Error::new(
                        spec.span,
                        format!(
                            "commentable counter column `{counter_column}` not found on \
                             model `{name}`; add the field (e.g. `#[default] pub \
                             {counter_column}: i64`), point the attribute at an \
                             existing one with `#[commentable(..., counter_cache = \
                             <field>)]`, or opt out with `#[commentable(..., \
                             counter_cache = false)]`"
                        ),
                    )
                    .to_compile_error();
                };
                // Two layers, exactly like `#[votable]`: a directed error for
                // the spellings that are definitely wrong, and the generated
                // `const` guard below for everything else — so
                // `std::primitive::i64` and honest aliases still compile.
                let counter_ty = counter_field.ty.to_token_stream().to_string();
                let definitely_not_i64: &[&str] = &[
                    "i8", "i16", "i32", "i128", "u8", "u16", "u32", "u64", "u128", "usize",
                    "isize", "f32", "f64", "bool", "String",
                ];
                if definitely_not_i64.contains(&counter_ty.as_str())
                    || counter_ty.starts_with("Option <")
                {
                    return syn::Error::new_spanned(
                        &counter_field.ty,
                        format!(
                            "commentable counter column `{counter_column}` on model \
                             `{name}` must be `i64` (BIGINT), found `{counter_ty}`; the \
                             counter is maintained with `SET c = c + 1` and read back \
                             as an `i64` — widen the column and the field"
                        ),
                    )
                    .to_compile_error();
                }
            }
            let cmt_has_deleted_at = all_fields
                .iter()
                .any(|f| f.ident.as_ref().is_some_and(|i| i == "deleted_at"));
            let cmt_has_tenant_id = all_fields
                .iter()
                .any(|f| f.ident.as_ref().is_some_and(|i| i == "tenant_id"));
            // A composite key cannot back a polymorphic parent: `commentable_id`
            // is ONE column, so a two-`#[id]` model has no single value to store
            // there. Reject rather than silently keying on the first component.
            let cmt_id_fields: Vec<&syn::Ident> = all_fields
                .iter()
                .filter(|f| has_attr(f, "id"))
                .filter_map(|f| f.ident.as_ref())
                .collect();
            if cmt_id_fields.len() > 1 {
                let listed = cmt_id_fields
                    .iter()
                    .map(|i| format!("`{i}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return syn::Error::new(
                    spec.span,
                    format!(
                        "`#[commentable]` requires a single `i64` primary key: model \
                         `{name}` declares a composite key ({listed}), and \
                         `commentable_id` is one column — it cannot address a \
                         composite-keyed row"
                    ),
                )
                .to_compile_error();
            }
            let cmt_pk_field = all_fields.iter().find(|f| has_attr(f, "id")).or_else(|| {
                all_fields.iter().find(|f| match &f.ty {
                    syn::Type::Path(tp) => tp.path.is_ident("i32") || tp.path.is_ident("i64"),
                    _ => false,
                })
            });
            let cmt_pk_ident = cmt_pk_field.and_then(|f| f.ident.as_ref());
            // The spec's `parent_pk` addresses the parent row in SQL: resolve
            // the physical column, honoring a `#[diesel(column_name)]` rename
            // on the `#[id]` field (#2662).
            let cmt_pk_column = physical_pk_column(cmt_pk_field.copied());
            emit_commentable_items(
                name,
                vis,
                spec,
                &table_name,
                &crate::commentable::ParentShape {
                    has_deleted_at: cmt_has_deleted_at,
                    has_tenant_id: cmt_has_tenant_id,
                    is_sharded: shard_key_field.is_some(),
                    pk_ident: cmt_pk_ident,
                    pk_column: &cmt_pk_column,
                },
            )
        }
    };

    // ── Counter caches (#1325) ──────────────────────────────────────────────
    // Resolved here (rather than beside `resolve_associations`) because the
    // spec needs `all_fields`: the foreign key must be a real field, and its
    // nullability decides whether `fk_of` wraps or forwards. A `deleted_at`
    // column makes the count reflect live rows only.
    let counter_caches_impl = {
        let cc_has_deleted_at = all_fields
            .iter()
            .any(|f| f.ident.as_ref().is_some_and(|i| i == "deleted_at"));
        // Same fallback every other primary-key consumer in this macro uses
        // (`id_field_names`, the factory PK, `#[votable]`): an explicit `#[id]`,
        // else the first integer field. Hard-requiring `#[id]` would reject
        // models the rest of `#[model]` accepts — and, because the error
        // short-circuits the whole macro, would bury it under a cascade of
        // "cannot find type" errors from the paired `#[repository]`.
        let cc_pk_ident = all_fields
            .iter()
            .find(|f| has_attr(f, "id"))
            .or_else(|| {
                all_fields.iter().find(|f| match &f.ty {
                    syn::Type::Path(tp) => tp.path.is_ident("i32") || tp.path.is_ident("i64"),
                    _ => false,
                })
            })
            .and_then(|f| f.ident.as_ref());
        match emit_counter_caches_impl(
            name,
            &table_name,
            cc_pk_ident,
            cc_has_deleted_at,
            &associations,
            &derivations,
            &all_fields,
        ) {
            Ok(tokens) => tokens,
            Err(err) => return err.to_compile_error(),
        }
    };

    let mut search_field_names = Vec::new();
    let mut search_field_weights = Vec::new();
    // #1191: the field idents backing the searchable columns, so the derived
    // `SearchIndexed::search_document` can extract their values, plus the
    // single `#[searchable(embed)]` field (if any) that feeds vector search.
    let mut search_field_idents: Vec<syn::Ident> = Vec::new();
    let mut search_embed_field: Option<String> = None;

    for field in &all_fields {
        let cfg = match parse_field_searchable(field) {
            Ok(cfg) => cfg,
            Err(err) => return err.to_compile_error(),
        };
        match cfg.kind {
            FieldSearchable::NotSearchable => {
                if cfg.embed {
                    // Unreachable through the parser (a bare `embed` still
                    // yields a searchable kind), but keep the invariant local.
                    return syn::Error::new_spanned(
                        field,
                        "`embed` requires the field to be #[searchable]",
                    )
                    .to_compile_error();
                }
            }
            weight_type => {
                let field_ident = named(field);
                let weight = match weight_type {
                    FieldSearchable::SearchableWithWeight(w) => w,
                    FieldSearchable::SearchableDefault | FieldSearchable::NotSearchable => {
                        "D".to_string()
                    }
                };
                let mut weight_chars = weight.chars();
                let (Some(weight_char), None) = (weight_chars.next(), weight_chars.next()) else {
                    return syn::Error::new_spanned(
                        field_ident,
                        "searchable weight must be a single character (A, B, C, or D)",
                    )
                    .to_compile_error();
                };
                if !['A', 'B', 'C', 'D'].contains(&weight_char) {
                    return syn::Error::new_spanned(
                        field_ident,
                        "searchable weight must be A, B, C, or D",
                    )
                    .to_compile_error();
                }
                if cfg.embed {
                    if let Some(existing) = &search_embed_field {
                        return syn::Error::new_spanned(
                            field_ident,
                            format!(
                                "only one field may be marked #[searchable(embed)]; `{existing}` \
                                 already is. A model has a single embedding per record — \
                                 concatenate the fields you want embedded into one column."
                            ),
                        )
                        .to_compile_error();
                    }
                    search_embed_field = Some(field_ident.to_string());
                }
                search_field_names.push(field_ident.to_string());
                search_field_weights.push(weight_char);
                search_field_idents.push(field_ident.clone());
            }
        }
    }

    if !is_searchable && search_embed_field.is_some() {
        return syn::Error::new_spanned(
            name,
            "#[searchable(embed)] requires the model to be marked #[searchable] \
             (add `#[searchable]` or `#[searchable(language = \"...\")]` above the struct)",
        )
        .to_compile_error();
    }

    let id_fields: Vec<&&Field> = all_fields.iter().filter(|f| has_attr(f, "id")).collect();

    // If no explicit #[id], default to first i32/i64 field
    let id_field_names: Vec<&syn::Ident> = if id_fields.is_empty() {
        all_fields
            .iter()
            .filter(|f| {
                if let syn::Type::Path(tp) = &f.ty {
                    tp.path.is_ident("i32") || tp.path.is_ident("i64")
                } else {
                    false
                }
            })
            .take(1)
            .filter_map(|f| f.ident.as_ref())
            .collect()
    } else {
        id_fields.iter().filter_map(|f| f.ident.as_ref()).collect()
    };

    // PK field ident + type — used by the test-support factory to generate
    // `__autumn_pk()` so association setters don't hardcode `.id`.
    let pk_field_for_factory: Option<(&syn::Ident, &syn::Type)> = if id_fields.is_empty() {
        all_fields
            .iter()
            .find(|f| {
                if let syn::Type::Path(tp) = &f.ty {
                    tp.path.is_ident("i32") || tp.path.is_ident("i64")
                } else {
                    false
                }
            })
            .and_then(|f| f.ident.as_ref().map(|id| (id, &f.ty)))
    } else {
        id_fields
            .first()
            .and_then(|f| f.ident.as_ref().map(|id| (id, &f.ty)))
    };

    // The physical key column, resolved once. Generated SQL addresses the
    // key through this ident, never through a hard-coded `id` (#3033).
    let pk_column_ident = column_ident(&physical_pk_column(primary_key_field(
        all_fields.iter().copied(),
    )));

    // Collect state machine specs from all fields (RED → GREEN: declarative SM
    // support). Emitted here — after the primary key is resolved — so an
    // `on_commit` effect (issue #1973) can derive its idempotency key from the
    // record's primary-key value.
    let sm_pk_ident: Option<&syn::Ident> = pk_field_for_factory.map(|(id, _)| id);
    let mut state_machine_impls: Vec<TokenStream> = Vec::new();
    for field in &all_fields {
        match parse_state_machine_spec(field) {
            Ok(Some(spec)) => {
                state_machine_impls.push(emit_state_machine_impl(name, &spec, sm_pk_ident));
            }
            Ok(None) => {}
            Err(err) => return err.to_compile_error(),
        }
    }

    // ── #1191: the engine-agnostic search index definition and document ─────
    //
    // #842 already emits `AutumnSearchableModel`, the metadata the in-core
    // Postgres/SQLite FTS reads. `SearchIndexed` is the pluggable half: it hands
    // `autumn-search` an `IndexDefinition` and a per-record `SearchDocument`, so any
    // backend — Postgres with pgvector, Meilisearch, a vector store — can index the
    // model with no hand-written glue.
    //
    // Emitted only for a model that is searchable, declares at least one searchable
    // field, and has an `i64` primary key, the id type every search index keys on and
    // the in-core FTS `search()` already assumes. A `#[searchable]` model with a `Uuid`
    // key keeps its #842 behaviour and simply has no plugin index.
    let search_pk_ident: Option<&syn::Ident> = pk_field_for_factory.and_then(|(id, ty)| {
        matches!(ty, syn::Type::Path(tp) if tp.path.is_ident("i64")).then_some(id)
    });
    let search_indexed_impl = match (is_searchable, search_pk_ident) {
        (true, Some(pk_ident)) if !search_field_idents.is_empty() => {
            // Diesel maps a struct field to the identically-named column, so
            // the `#[id]` field's ident IS the key column name.
            let search_pk_column = pk_ident.to_string();
            let field_names = search_field_names.clone();
            let field_weights = search_field_weights.clone();
            let field_idents = search_field_idents.clone();
            let embed_const = search_embed_field.as_ref().map_or_else(
                || quote! { ::core::option::Option::None },
                |field| quote! { ::core::option::Option::Some(#field) },
            );
            let embed_extract = search_embed_field.as_ref().map_or_else(
                || quote! {},
                |field| {
                    let ident = syn::Ident::new(field, name.span());
                    quote! {
                        // An empty embed source stays `None`: embedding the
                        // empty string would cost a provider call and pollute
                        // k-NN results with a meaningless vector.
                        let __autumn_embed =
                            ::autumn_web::search::SearchTextValue::search_text_value(&self.#ident);
                        if !__autumn_embed.is_empty() {
                            __autumn_doc.embed_text = ::core::option::Option::Some(__autumn_embed);
                        }
                    }
                },
            );
            // A model with a `tenant_id` column carries its tenant into every document,
            // so any backend can fail closed on a cross-tenant read.
            //
            // Keyed on the name and the type. An unrelated `tenant_id: i64` would
            // otherwise stamp `tenant_id = "42"` on every document and make every
            // real-tenant search return nothing, and a `tenant_id` of some other type
            // would fail to compile inside generated code, pointing at a trait the user
            // never mentioned. The rest of the macro's tenancy path accepts `String`,
            // `TenantId` and an `Option` of either, so this check must too: a
            // `TenantId` column it missed would index every document with no tenant.
            //
            // This is the column check only. Whether the index is scoped to the tenant
            // is resolved at runtime from the repository — see `#tenant_scoped_expr`.
            let has_tenant_column = all_fields.iter().any(|f| {
                f.ident.as_ref().is_some_and(|i| i == "tenant_id") && is_tenant_id_shaped(&f.ty)
            });
            // Tenant scoping follows `#[repository(tenant_scoped)]`, exactly as
            // soft-delete follows `#[repository(soft_delete)]`, and for the same reason.
            // A `tenant_id` column that is denormalized or audit data, on a repository
            // that does not opt in, has unscoped finders; marking its index
            // tenant-scoped anyway would make every search outside a tenant context
            // fail with `TenantContextMissing` and every search inside one silently
            // filter, neither of which matches the app's own reads.
            //
            // Column presence is still required: with no `tenant_id` the documents
            // carry no tenant to filter on, so scoping would match nothing.
            let tenant_scoped_expr = if has_tenant_column {
                quote! { <Self>::__autumn_repo_tenant_scope() }
            } else {
                quote! { false }
            };
            let tenant_extract = if has_tenant_column {
                quote! {
                    let __autumn_tenant =
                        ::autumn_web::search::SearchTextValue::search_text_value(&self.tenant_id);
                    if !__autumn_tenant.is_empty() {
                        __autumn_doc.tenant_id = ::core::option::Option::Some(
                            ::autumn_web::tenancy::TenantId::from(__autumn_tenant),
                        );
                    }
                }
            } else {
                quote! {}
            };

            quote! {
                impl ::autumn_web::search::SearchIndexed for #name {
                    const SEARCH_INDEX: &'static str = #table_name;
                    const SEARCH_EMBED_FIELD: ::core::option::Option<&'static str> = #embed_const;

                    fn index_definition() -> ::autumn_web::search::IndexDefinition {
                        // In scope so the blanket `false` defaults resolve for
                        // a model whose repository is not `soft_delete` /
                        // `tenant_scoped` (or that has no repository at all).
                        // An inherent override emitted by `#[repository(...)]`
                        // still wins — see the unqualified `<Self>::` calls.
                        use ::autumn_web::preload::AutumnPreloadScopeExt as _;

                        const __AUTUMN_SEARCH_INDEX_FIELDS:
                            &[::autumn_web::search::SearchIndexField] = &[
                            #(::autumn_web::search::SearchIndexField::new(
                                #field_names,
                                #field_weights,
                            )),*
                        ];
                        ::autumn_web::search::IndexDefinition::new(
                            #table_name,
                            #search_language,
                            __AUTUMN_SEARCH_INDEX_FIELDS,
                            #embed_const,
                            #tenant_scoped_expr,
                        )
                        // The REAL key column, not the conventional `id`: a
                        // backend that rebuilds documents from the source table
                        // (backfill, reindex) selects and paginates on it, and
                        // a model keyed on `article_id` would otherwise fail at
                        // runtime with an undefined column.
                        .with_key_column(#search_pk_column)
                        // Resolved at runtime through the same seam preload
                        // uses: `#[repository(soft_delete)]` overrides this
                        // inherently on the model, and `#[model]` cannot see the
                        // repository attribute. A `deleted_at` column alone does
                        // not mean soft delete — it is often audit history, and
                        // those rows must stay indexed because the model's
                        // finders still return them.
                        //
                        // Unqualified `<Self>::`, never `<Self as Trait>::`: the
                        // override is an inherent associated fn, and naming the
                        // trait would resolve past it to the blanket `false`
                        // default, silently disabling the filter for every
                        // genuinely soft-deleted model.
                        .with_soft_delete(<Self>::__autumn_repo_soft_delete_scope())
                    }

                    fn search_id(&self) -> i64 {
                        self.#pk_ident
                    }

                    fn search_document(&self) -> ::autumn_web::search::SearchDocument {
                        let mut __autumn_doc = ::autumn_web::search::SearchDocument::new(
                            #table_name,
                            self.#pk_ident,
                        );
                        #(
                            __autumn_doc = __autumn_doc.with_field(
                                #field_names,
                                #field_weights,
                                ::autumn_web::search::SearchTextValue::search_text_value(
                                    &self.#field_idents,
                                ),
                            );
                        )*
                        #embed_extract
                        #tenant_extract
                        __autumn_doc
                    }
                }
            }
        }
        _ => quote! {},
    };

    // Fields for NewX: exclude #[id], #[default], #[lock_version], and auto-detected ID fields
    let fields_for_new: Vec<&&Field> = all_fields
        .iter()
        .filter(|f| {
            !excluded_from_new(f)
                && f.ident
                    .as_ref()
                    .is_some_and(|id| !id_field_names.contains(&id))
        })
        .collect();

    // The single #[lock_version] field (if any). Only one is supported; the
    // first one wins. The field is excluded from NewX but is included in
    // UpdateX as a plain (non-Patch) required field so the client always
    // sends the version they read.
    let lock_version_field: Option<&&Field> =
        all_fields.iter().find(|f| has_attr(f, "lock_version"));

    // Validate #[factory_assoc] attributes before using them.
    if let Some(err) = validate_factory_assoc_attrs(&all_fields) {
        return err;
    }

    // Collect `#[encrypted]` columns (validated to be non-null `String`).
    // Each entry: (column, deterministic, admin_visible, versioned_ciphertext).
    let mut encrypted_columns: Vec<(String, bool, bool, bool)> = Vec::new();
    for f in &all_fields {
        if let Err(err) = validate_encrypted_field(f) {
            return err.to_compile_error();
        }
        if let Err(err) = super::secret_fields::validate_secret_field(f) {
            return err.to_compile_error();
        }
        if let Err(err) = validate_time_field(f) {
            return err.to_compile_error();
        }
        match parse_field_encrypted(f) {
            Ok(spec) if spec.is_encrypted() => {
                let col = named(f).to_string();
                encrypted_columns.push((
                    col,
                    spec.mode == EncryptedMode::Deterministic,
                    spec.admin_visible,
                    spec.versioned_ciphertext,
                ));
            }
            Ok(_) => {}
            Err(err) => return err.to_compile_error(),
        }
    }

    // Collect `#[classified]` columns (issue #1654, validated to be non-null
    // `String`). Each entry: (field ident, column name, generated field marker).
    let mut classified_columns: Vec<(&syn::Ident, String, syn::Ident)> = Vec::new();
    for f in &all_fields {
        if let Err(err) = validate_classified_field(f) {
            return err.to_compile_error();
        }
        if !field_is_classified(f) {
            continue;
        }
        let ident = named(f);
        classified_columns.push((
            ident,
            unraw_ident(ident),
            classified_marker_ident(name, ident),
        ));
    }
    let has_classified = !classified_columns.is_empty();
    // A struct-level `#[serde(rename_all = ...)]` desyncs the manifest row (Rust
    // name) from the wire name it is reviewed against, exactly as it does for
    // encrypted columns.
    if has_classified && attrs_have_serde_rename_all(outer_attrs) {
        return syn::Error::new_spanned(
            name,
            "`#[serde(rename_all = ...)]` cannot be combined with `#[classified]` fields in \
             v1: classified columns are registered in the data-flow manifest under their \
             Rust names, which must match the names the manifest is reviewed against.",
        )
        .to_compile_error();
    }
    let classified_column_names: Vec<&str> = classified_columns
        .iter()
        .map(|(_, col, _)| col.as_str())
        .collect();

    // Collect `#[confidential]` columns (issue #1771, validated to be `Sealed`).
    // Each entry: (column name, blind-index companion column).
    let mut confidential_columns: Vec<(String, Option<String>)> = Vec::new();
    // One type assertion per confidential field. The attribute checks the field's
    // type by name, which is a friendly diagnostic but not a proof: an app type
    // that happens to be called `Sealed` would otherwise earn every guarantee the
    // registry then claims, over a column holding plaintext. This is the proof.
    let mut confidential_type_assertions: Vec<TokenStream> = Vec::new();
    for f in &all_fields {
        if let Err(err) = validate_confidential_field(f, &all_fields) {
            return err.to_compile_error();
        }
        let spec = match parse_field_confidential(f) {
            Ok(spec) => spec,
            Err(err) => return err.to_compile_error(),
        };
        if !spec.present {
            continue;
        }
        let ident = named(f);
        let bidx = spec.blind_index.then(|| blind_index_column(ident));
        confidential_type_assertions.push(quote! {
            const _: () = {
                #[allow(dead_code)]
                fn __autumn_confidential_column_is_sealed(
                    m: &#name,
                ) -> &::autumn_web::confidential::Sealed {
                    &m.#ident
                }
            };
        });
        if let Some(ref bidx_name) = bidx {
            let bidx_ident = format_ident!("{bidx_name}");
            confidential_type_assertions.push(quote! {
                const _: () = {
                    #[allow(dead_code)]
                    fn __autumn_blind_index_column_is_a_token(
                        m: &#name,
                    ) -> &::autumn_web::confidential::BlindIndex {
                        &m.#bidx_ident
                    }
                };
            });
        }
        confidential_columns.push((unraw_ident(ident), bidx));
    }
    // A struct-level `#[serde(rename_all = ...)]` desyncs the registered column
    // name from the wire name, exactly as it does for encrypted columns.
    if !confidential_columns.is_empty() && attrs_have_serde_rename_all(outer_attrs) {
        return syn::Error::new_spanned(
            name,
            "`#[serde(rename_all = ...)]` cannot be combined with `#[confidential]` fields \
             (issue #1771): confidential columns are registered under their Rust names, \
             which the log filter, version history and admin redaction key off.",
        )
        .to_compile_error();
    }
    // A container conversion decides the serialized keys, and version history
    // snapshots the model through `Serialize`. A `Wire` type that moves the
    // sealed column under another key would carry the envelope past the
    // sensitive-column lookup and into the history table; `from`/`try_from` are
    // the same bypass on the way in. `transparent` is worse: the model
    // serializes as the bare envelope, so the snapshot is a string, and
    // `compute_diff_owned` returns no change at all for a non-object value.
    if !confidential_columns.is_empty()
        && let Some(key) = attrs_have_serde_shape_conversion(outer_attrs)
    {
        let key = serde_key_display(key);
        return syn::Error::new_spanned(
            name,
            format!(
                "`#[serde({key})]` cannot be combined with `#[confidential]` fields \
                 (issue #1771): the attribute decides the serialized shape, so version \
                 history and the raw-request filters — which key off the model's own field \
                 names — cannot see the sealed column or its token through it."
            ),
        )
        .to_compile_error();
    }

    // The field-level rule refuses the same omission written on the field. On
    // the container it needs no field attribute at all: serde fills every key
    // the request leaves out, and both wrappers implement `Default`, so the row
    // takes an envelope no key opens or a token that indexes no envelope.
    if !confidential_columns.is_empty() && attrs_have_serde_container_default(outer_attrs) {
        return syn::Error::new_spanned(
            name,
            "`#[serde(default)]` cannot be combined with `#[confidential]` fields \
             (issue #1771): it lets a request omit the sealed column or its blind-index \
             companion, and both wrappers implement `Default`, so the row stores an \
             envelope no key opens or a token that indexes no envelope. The client's own \
             bytes are the only valid value for either column.",
        )
        .to_compile_error();
    }
    let confidential_column_names: Vec<&str> = confidential_columns
        .iter()
        .map(|(col, _)| col.as_str())
        .collect();
    // A shard key routes a write by reading the column, which a sealed value
    // cannot answer.
    if let Ok(Some(shard_key)) = parse_model_shard_key(outer_attrs)
        && confidential_column_names.contains(&shard_key.as_str())
    {
        return syn::Error::new_spanned(
            name,
            format!(
                "`{shard_key}` is this model's shard key, so it cannot be \
                 `#[confidential]`: the router reads the column to pick a shard, and \
                 a sealed value is opaque to the server."
            ),
        )
        .to_compile_error();
    }
    let confidential_inventory: Vec<TokenStream> = confidential_columns
        .iter()
        .map(|(col, bidx)| {
            let bidx = bidx.as_ref().map_or_else(
                || quote! { ::core::option::Option::None },
                |b| quote! { ::core::option::Option::Some(#b) },
            );
            quote! {
                ::autumn_web::reexports::inventory::submit! {
                    ::autumn_web::confidential::ConfidentialColumnDescriptor {
                        model: stringify!(#name),
                        table: #table_name,
                        column: #col,
                        blind_index: #bidx,
                    }
                }
            }
        })
        .collect();

    // Collect `#[translatable]` columns (issue #1384, validated to be
    // non-null `Translated`). Each entry is the field ident; the column name is
    // the Rust field name, which is also the key the field-name-driven
    // `available_locales` / `is_translated` accessors match on.
    let mut translatable_columns: Vec<&syn::Ident> = Vec::new();
    for f in &all_fields {
        if let Err(err) = validate_translatable_field(f) {
            return err.to_compile_error();
        }
        if field_is_translatable(f)
            && let Some(ident) = f.ident.as_ref()
        {
            translatable_columns.push(ident);
        }
    }
    // `unraw()` for the same reason as in `emit_translatable_items`: the column
    // registered here must be the real DB column name.
    let translatable_column_names: Vec<String> = translatable_columns
        .iter()
        .map(|i| unraw_ident(i))
        .collect();
    let translatable_inventory: Vec<TokenStream> = translatable_column_names
        .iter()
        .map(|col| {
            quote! {
                ::autumn_web::reexports::inventory::submit! {
                    ::autumn_web::i18n::TranslatableColumnDescriptor {
                        model: stringify!(#name),
                        table: #table_name,
                        column: #col,
                    }
                }
            }
        })
        .collect();
    let translatable_items = emit_translatable_items(name, &translatable_columns);
    let column_consts = emit_column_consts(name, &table_ident, &all_fields, column_consts_enabled);

    // Collect `#[collaborative]` columns (issue #1806, validated to be
    // non-null `CollabText`). Same keying rule as `#[translatable]`: the
    // column name is the Rust field name, which is also the key the
    // field-name-driven `collaborative` / `collaborative_mut` accessors and
    // the session hub match on.
    let mut collaborative_columns: Vec<&syn::Ident> = Vec::new();
    for f in &all_fields {
        if let Err(err) = validate_collaborative_field(f) {
            return err.to_compile_error();
        }
        if field_is_collaborative(f)
            && let Some(ident) = f.ident.as_ref()
        {
            collaborative_columns.push(ident);
        }
    }
    // A struct-level `#[serde(rename_all = ...)]` desyncs the registry (Rust
    // name) from the serialized key, exactly as it does for encrypted and
    // classified columns — and here it is worse than a reporting mismatch:
    // `CollabResolver` looks the field up by the registered name in a sync
    // payload that carries the renamed one, finds neither side's document,
    // and silently falls back to last-write-wins. That is the data loss the
    // whole feature exists to prevent, so reject the combination.
    if !collaborative_columns.is_empty() && attrs_have_serde_rename_all(outer_attrs) {
        return syn::Error::new_spanned(
            name,
            "`#[serde(rename_all = ...)]` cannot be combined with `#[collaborative]` fields:              collaborative columns are registered under their Rust names, which must match              the serialized keys `CollabResolver` looks for in an offline-sync payload. A              renamed key would make the resolver miss the field and fall back to              last-write-wins, discarding one side's edits.",
        )
        .to_compile_error();
    }
    let collaborative_column_names: Vec<String> = collaborative_columns
        .iter()
        .map(|i| unraw_ident(i))
        .collect();
    let collaborative_inventory: Vec<TokenStream> = collaborative_column_names
        .iter()
        .map(|col| {
            quote! {
                ::autumn_web::reexports::inventory::submit! {
                    ::autumn_web::collab::CollaborativeColumnDescriptor {
                        model: stringify!(#name),
                        table: #table_name,
                        column: #col,
                    }
                }
            }
        })
        .collect();
    let collaborative_items = emit_collaborative_items(name, &collaborative_columns);

    // Collect `#[normalize]` columns (validated to be non-null `String`).
    // Each entry: (field ident, lookup key, normalizer chain).
    // The lookup key is the *Rust* field name (the diesel column), because the
    // derived `#[repository]` `find_by_`/`count_by_` finder passes the Rust
    // field name to `normalize_lookup` (mirroring how `#[encrypted]` keys its
    // registry off the field ident). Keying on the serde-serialized name would
    // desync the arm from the finder and silently skip normalization for a
    // renamed column. (#1379)
    let mut normalized_columns: Vec<(&syn::Ident, String, Vec<Normalizer>)> = Vec::new();
    for f in &all_fields {
        if let Err(err) = validate_normalize_field(f) {
            return err.to_compile_error();
        }
        if !field_has_normalize(f) {
            continue;
        }
        let ident = named(f);
        let lookup_key = ident.to_string();
        match parse_field_normalize(f) {
            Ok(ops) => normalized_columns.push((ident, lookup_key, ops)),
            Err(err) => return err.to_compile_error(),
        }
    }

    // A struct-level `#[serde(rename_all = ...)]` also desyncs encrypted-column
    // registration (Rust name) from the serialized key — reject it when any field
    // is encrypted (see `field_has_serde_rename` for the per-field case).
    if !encrypted_columns.is_empty() && attrs_have_serde_rename_all(outer_attrs) {
        return syn::Error::new_spanned(
            name,
            "`#[serde(rename_all = ...)]` cannot be combined with `#[encrypted]` fields in v1: \
             encrypted columns are registered under their Rust names, which must match the \
             serialized keys used by version history / log scrubbing / admin redaction.",
        )
        .to_compile_error();
    }
    let encrypted_column_names: Vec<&str> =
        encrypted_columns.iter().map(|(c, ..)| c.as_str()).collect();
    // Diesel's `AsChangeset`/`Insertable` derives expand `column.eq(value)` in
    // the model's module scope when `serialize_as` is present, which needs
    // `ExpressionMethods` in scope. Bring it in anonymously (only for models with
    // encrypted, classified or time columns) so app authors don't have to add the
    // import themselves.
    let has_time_columns = all_fields.iter().any(|f| time_column(&f.ty).is_some());
    let encrypted_use =
        if encrypted_columns.is_empty() && classified_columns.is_empty() && !has_time_columns {
            quote! {}
        } else {
            quote! {
                #[allow(unused_imports)]
                use ::autumn_web::reexports::diesel::ExpressionMethods as _;
            }
        };
    // Encrypt encrypted columns in the durable commit-hook payload so secrets are
    // never persisted in plaintext to `autumn_repository_commit_hooks` (#805).
    let commit_hook_encrypt_stmt = if encrypted_columns.is_empty() {
        quote! {}
    } else {
        quote! {
            ::autumn_web::encryption::encrypt_persisted_columns_in_value(
                #table_name,
                &mut __autumn_value,
            );
        }
    };
    // Symmetric inverse: when a durable commit-hook record is read back to drive
    // `after_*_commit`, decrypt the encrypted columns first so replayed hooks
    // receive plaintext model values, exactly as on the normal repository path.
    let commit_hook_decrypt_stmt = if encrypted_columns.is_empty() {
        quote! {}
    } else {
        quote! {
            ::autumn_web::encryption::decrypt_persisted_columns_in_value(
                #table_name,
                &mut __autumn_decoded_value,
            );
        }
    };
    // For models with encrypted columns, replace the derived `Debug` on every
    // plaintext-holding struct (query, New*, Update*, Changeset) with a redacting
    // manual impl so values never leak through `Debug`/panic output — including
    // update payloads whose `Patch<String>` would otherwise print `Set("secret")`
    // (#805 AC, composes with #697).
    // (`factory_name` is bound here rather than beside the factory builder so
    // the redacting Debug impl below can name it, mirroring `changeset_name`.)
    let factory_name = format_ident!("{name}Factory");
    let lock_version_ident: Option<&syn::Ident> = lock_version_field.and_then(|f| f.ident.as_ref());
    let mutable_idents: Vec<&syn::Ident> = fields_for_new
        .iter()
        .map(|f| named(f))
        .chain(lock_version_ident)
        .collect();
    // A `#[private]` column is hidden from `Debug` too, so `?model` in a log
    // line does not print it.
    let private_column_names: Vec<String> = all_fields
        .iter()
        .filter(|f| field_is_private(f))
        .map(|f| named(f).to_string())
        .collect();
    let private_column_names: Vec<&str> = private_column_names.iter().map(String::as_str).collect();
    let (
        name_debug_derive,
        name_debug_impl,
        new_debug_derive,
        new_debug_impl,
        update_debug_derive,
        update_debug_impl,
        changeset_debug_derive,
        changeset_debug_impl,
        factory_debug_derive,
        factory_debug_impl,
    ) = if encrypted_columns.is_empty()
        && classified_columns.is_empty()
        && private_column_names.is_empty()
    {
        (
            quote! { Debug, },
            quote! {},
            quote! { Debug, },
            quote! {},
            quote! { Debug, },
            quote! {},
            quote! { Debug, },
            quote! {},
            quote! { Debug, },
            quote! {},
        )
    } else {
        let all_idents: Vec<&syn::Ident> = all_fields.iter().map(|f| named(f)).collect();
        let new_idents: Vec<&syn::Ident> = fields_for_new.iter().map(|f| named(f)).collect();
        (
            quote! {},
            redacting_debug_impl(
                name,
                &all_idents,
                &encrypted_column_names,
                &classified_column_names,
                &private_column_names,
            ),
            quote! {},
            redacting_debug_impl(
                &new_name,
                &new_idents,
                &encrypted_column_names,
                &classified_column_names,
                &private_column_names,
            ),
            quote! {},
            redacting_debug_impl(
                &update_name,
                &mutable_idents,
                &encrypted_column_names,
                &classified_column_names,
                &private_column_names,
            ),
            quote! {},
            redacting_debug_impl(
                &changeset_name,
                &mutable_idents,
                &encrypted_column_names,
                &classified_column_names,
                &private_column_names,
            ),
            // #2373: the factory holds the same plaintext-bearing columns and is
            // the struct most likely to be printed while debugging a test, so it
            // gets the same redacting `Debug` as the other four rather than a
            // derived one.
            quote! {},
            redacting_debug_impl(
                &factory_name,
                &new_idents,
                &encrypted_column_names,
                &classified_column_names,
                &private_column_names,
            ),
        )
    };
    // #1654: a model holding a classified column does not implement `Serialize`.
    // That is the whole guarantee at the model level: every sink autumn gates is
    // reached through `Serialize`, so withholding it makes `Json(model)` a build
    // failure instead of a leak. `Deserialize` is untouched -- taking the data in
    // is not a release.
    let query_serde_derive = if has_classified {
        quote! { #[derive(::serde::Deserialize)] }
    } else {
        quote! { #[derive(::serde::Serialize, ::serde::Deserialize)] }
    };
    // One zero-sized marker per classified column. It names the field inside the
    // compiler diagnostic when a leak is attempted, keys a `declassify!` boundary
    // to exactly one column, and publishes the manifest row.
    let compat_suffix = format!("@{}", classified_compat_version());
    let classified_items: Vec<TokenStream> = classified_columns
        .iter()
        .map(|(ident, col, marker)| {
            let doc = format!(
                "Field marker for the `#[classified]` column `{}::{}` (issue #1654).\n\n\
                 Name it in [`declassify!`](autumn_web::declassify) to declare a boundary \
                 that releases this column, and nothing else.",
                unraw_ident(name),
                col,
            );
            quote! {
                #[doc = #doc]
                #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
                #vis struct #marker;

                impl ::autumn_web::classify::ClassifiedField for #marker {
                    const MODEL: &'static str = stringify!(#name);
                    // The path has module and crate version. The manifest
                    // keys on it. Two linked crates, or two incompatible
                    // versions of one crate, can each define a `Customer`
                    // with a classified `email`. A bare name or module path
                    // would merge them into one row.
                    const MODEL_PATH: &'static str =
                        concat!(module_path!(), #compat_suffix, "::", stringify!(#name));
                    const FIELD: &'static str = #col;
                    const CLASSIFICATION: ::autumn_web::classify::Classification =
                        ::autumn_web::classify::Classification::PersonalData;
                }

                ::autumn_web::reexports::inventory::submit! {
                    ::autumn_web::classify::manifest::ClassifiedFieldDescriptor {
                        model: stringify!(#name),
                        model_path: concat!(module_path!(), #compat_suffix, "::", stringify!(#name)),
                        field: #col,
                        classification: ::autumn_web::classify::Classification::PersonalData,
                    }
                }

                // Keep the field ident referenced so a marker can never outlive a
                // renamed column without the rename being noticed here.
                const _: () = {
                    #[allow(dead_code)]
                    fn __autumn_classified_column_exists(m: &#name) -> &::autumn_web::classify::Classified<::std::string::String, #marker> {
                        &m.#ident
                    }
                };
            }
        })
        .collect();

    let encrypted_inventory: Vec<TokenStream> = encrypted_columns
        .iter()
        .map(
            |(col, deterministic, admin_visible, versioned_ciphertext)| {
                quote! {
                    ::autumn_web::reexports::inventory::submit! {
                        ::autumn_web::encryption::EncryptedColumnDescriptor {
                            model: stringify!(#name),
                            table: #table_name,
                            column: #col,
                            deterministic: #deterministic,
                            admin_visible: #admin_visible,
                            versioned_ciphertext: #versioned_ciphertext,
                        }
                    }
                }
            },
        )
        .collect();

    // Fields for UpdateX: Patch fields (from fields_for_new) plus the
    // lock_version field (plain required type, not Patch<T>).

    // Check if any field has #[validate(...)]
    let has_validation = all_fields.iter().any(|f| !validate_attrs(f).is_empty());

    // Build query struct fields (strip #[id], #[indexed], #[validate])
    // #1654: the field marker for a `#[classified]` column, or `None`. Every
    // generated struct that carries the column -- the read struct, `NewX`,
    // `UpdateX` and the changeset -- looks it up through here so they cannot
    // drift apart on whether the column is classified.
    let classified_marker_for = |f: &Field| -> Option<&syn::Ident> {
        let ident = f.ident.as_ref()?;
        classified_columns
            .iter()
            .find(|(cid, ..)| *cid == ident)
            .map(|(_, _, marker)| marker)
    };
    // The Diesel column mapping for a classified field. Write-only structs
    // (`NewX`, the changeset) need `serialize_as` alone; the read struct also
    // needs `deserialize_as`.
    let classified_serialize_as = |marker: &syn::Ident| {
        quote! {
            #[diesel(serialize_as = ::autumn_web::classify::ClassifiedText<#marker>)]
        }
    };

    let query_fields: Vec<TokenStream> = all_fields
        .iter()
        .map(|f| {
            let ident = &f.ident;
            let ty = &f.ty;
            let attrs = user_attrs(f);
            // #1778: keep the field's full `#[validate(...)]` rules on the read
            // model, so the effective merged model (existing row plus patch) can be
            // validated on the update path via `from_patch`. The model's fields are
            // concrete `T`, not `Patch<T>`, so every validator compiles and runs
            // here — including the ones `Patch<T>` cannot express (`ip` on
            // `Option`, `does_not_contain`, and the cross-field `custom`,
            // `must_match`, `nested`) — without hitting the E0119 coherence walls
            // that block them there. `nested` carries its own hazard even here: see
            // `NON_PATCH_VALIDATORS`'s doc comment for the `ValidateExt` collision.
            // The struct derives `validator::Validate` only when `has_validation` is
            // set, so the attribute is always registered when present.
            let val_attrs = validate_attrs(f);
            // Encrypted columns route through an AEAD wrapper transparently:
            // `serialize_as` encrypts on write, `deserialize_as` decrypts on read.
            // The public field stays a plain `String` (plaintext in Rust code).
            let enc = encrypted_wrapper_path(
                parse_field_encrypted_mode(f).unwrap_or(EncryptedMode::None),
            )
            .map(|w| quote! { #[diesel(serialize_as = #w, deserialize_as = #w)] });
            // #1374: a `#[private]` column (or an `#[encrypted]` column not
            // opted back in via `admin_visible`) is excluded from the model's
            // `Serialize` impl so it never leaks into JSON responses, while the
            // field itself stays a normal queryable column and the write path
            // (New*/Update*/Changeset) is unaffected. `skip_serializing` (not
            // `skip`) keeps `Deserialize` intact.
            let private = (field_hidden_from_json(f) && !field_already_skips_serialization(f))
                .then(|| quote! { #[serde(skip_serializing)] });
            // #1654: a `#[classified]` column is generated as the taint wrapper
            // rather than a bare `String`, so the classification is a property of the
            // type. Diesel round-trips through the opaque `ClassifiedText` column
            // wrapper, the only conversion out of `Classified` that is not a
            // declassification, and it dead-ends in the database. The Diesel wrapper
            // carries the same marker as the field: an `F`-erasing column type would
            // let a value go in as one column and come back out as another, releasing
            // it through the wrong boundary and recording it against the wrong column.
            let classified_marker = classified_marker_for(f);
            let (ident_ty, classified_diesel) = classified_marker.map_or_else(
                || (quote! { #ty }, quote! {}),
                |marker| {
                    (
                        quote! { ::autumn_web::classify::Classified<#ty, #marker> },
                        quote! {
                            #[diesel(
                                serialize_as = ::autumn_web::classify::ClassifiedText<#marker>,
                                deserialize_as = ::autumn_web::classify::ClassifiedText<#marker>
                            )]
                        },
                    )
                },
            );
            let time_diesel = time_column_diesel_attr(ty, true);
            quote! { #(#val_attrs)* #(#attrs)* #enc #classified_diesel #time_diesel #private pub #ident: #ident_ty }
        })
        .collect();

    // Build NewX fields (non-ID, propagate #[validate])
    let new_fields: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = &f.ident;
            let ty = &f.ty;
            let val_attrs = validate_attrs(f);
            let enc = encrypted_wrapper_path(
                parse_field_encrypted_mode(f).unwrap_or(EncryptedMode::None),
            )
            .map(|w| quote! { #[diesel(serialize_as = #w)] });
            // Non-nullable `bool` columns render as a checkbox in `form_for`
            // (see `emit_form_model_impl`), and an unchecked HTML checkbox
            // submits *no* key at all — a hidden `false` sibling is not an
            // option because serde_urlencoded rejects duplicate keys (see
            // `checkbox_input`'s doc in crates/autumn-web/src/form/basic_inputs.rs). Mark the field
            // `#[serde(default)]` so a missing key decodes as `false` instead
            // of failing with "missing field", mirroring the scaffold's
            // `{Model}Form` convention.
            let bool_default = (!is_option_type(ty) && type_name_str(ty) == "bool")
                .then(|| quote! { #[serde(default)] });
            // Datetime columns render as `<input type="datetime-local">` in
            // `form_for`, whose submitted value carries no timezone offset —
            // the default `Deserialize` for `Timestamp` would reject even an
            // unchanged pre-filled value as a 400. Wire the tolerant
            // deserializer (which also still accepts RFC 3339 JSON bodies);
            // see `datetime_local_serde_attr`.
            let datetime_local = datetime_local_serde_attr(ty);
            let time_diesel = time_column_diesel_attr(ty, false);
            // #1654 (review round 2): the write structs carry the taint wrapper too.
            // Taking personal data in is not a release — `Classified` keeps its
            // `Deserialize`, and the declarative validators see through it (see
            // `crates/autumn-web/src/classify/validate.rs`), so the form and validation paths
            // are unaffected. What must not happen is the plaintext moving back out:
            // these fields are `pub`, so a bare `String` here let a handler write
            // `Json(View { email: input.email })` and release the value with no
            // boundary and no audit record. `skip_serializing` alone cannot stop that
            // — it governs only serializing the write struct itself.
            let classified = classified_marker_for(f);
            let classified_skip = ((classified.is_some()
                && !field_already_skips_serialization(f))
                || super::secret_fields::write_field_needs_secret_skip(f))
            .then(|| quote! { #[serde(skip_serializing)] });
            let (new_ty, classified_diesel) = classified.map_or_else(
                || (quote! { #ty }, quote! {}),
                |marker| {
                    (
                        quote! { ::autumn_web::classify::Classified<#ty, #marker> },
                        classified_serialize_as(marker),
                    )
                },
            );
            // `None` in a plain `Option` column inserts the column's default. A wrapper
            // (`serialize_as`) always writes a value, `NULL` for `None`. See the struct
            // attribute on `NewX`.
            let none_default = (enc.is_none()
                && classified.is_none()
                && time_diesel.is_none()
                && is_diesel_option(ty))
            .then(|| quote! { #[diesel(treat_none_as_default_value = true)] });
            quote! { #(#val_attrs)* #enc #classified_diesel #time_diesel #none_default #bool_default #datetime_local #classified_skip pub #ident: #new_ty }
        })
        .collect();

    // Build UpdateX fields:
    // - Regular mutable fields: `Patch<T>`, propagating the field's `#[validate]`
    //   attributes (#1719). The struct derives `validator::Validate` below and
    //   `Patch<T>` implements validator's per-field traits (see
    //   `crates/autumn-web/src/hooks.rs`), so a failing declarative rule (`length`, `email`,
    //   `url`, `range`, `contains`, …) on a `Set` value surfaces as a 422 on
    //   PATCH/PUT, while an absent `Unchanged`/`Clear` field is skipped, mirroring
    //   create. `required` is the one non-skip rule: its `Patch<T>` impl fails
    //   `Clear`/`Set(None)`, so a PATCH cannot null a required column.
    //   Non-declarative and struct-level validators (`custom`, `must_match`,
    //   `nested`, `credit_card`, `non_control_character`) have no usable `Patch<T>`
    //   impl and are filtered out by `validate_attrs_for_patch`; they still run on
    //   `NewX`. See that helper for the create-vs-update limitation.
    // - `#[lock_version]` field: a plain required `T`. The client supplies the
    //   version it read, and the framework increments it atomically.
    let mut update_fields: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = &f.ident;
            let ty = &f.ty;
            // #1719: `Patch<T>` only implements validator's per-field
            // declarative traits, so non-declarative/struct-level validators
            // (`custom`, `must_match`, `nested`, …) must be stripped here or the
            // `UpdateModel` would fail to compile or misvalidate. `NewModel`
            // keeps them all.
            let val_attrs = validate_attrs_for_patch(f);
            // #1654: see the `NewX` comment -- the patch carries the wrapper for
            // the same reason. `Patch<T>` forwards `Deserialize` and every
            // declarative validator to `T`, so `Patch<Classified<T, F>>` keeps
            // both.
            let classified = classified_marker_for(f);
            let classified_skip: Option<syn::Attribute> = ((classified.is_some()
                && !field_already_skips_serialization(f))
                || super::secret_fields::write_field_needs_secret_skip(f))
            .then(|| syn::parse_quote! { #[serde(skip_serializing)] });
            // `Unchanged` is absent on the wire, so a round trip keeps it.
            let patch_serde = patch_serde_attr(classified_skip.as_slice());
            let patch_ty = classified.map_or_else(
                || quote! { #ty },
                |marker| quote! { ::autumn_web::classify::Classified<#ty, #marker> },
            );
            quote! {
                #(#val_attrs)*
                #patch_serde
                #classified_skip
                pub #ident: ::autumn_web::hooks::Patch<#patch_ty>
            }
        })
        .collect();
    if let Some(lv_field) = lock_version_field {
        let ident = &lv_field.ident;
        let ty = &lv_field.ty;
        update_fields.push(quote! {
            pub #ident: #ty
        });
    }

    // Build XField enum variants (one per mutable field, PascalCase)
    let field_enum_name = format_ident!("{name}Field");
    let field_enum_variants: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = named(f);
            let variant = format_ident!("{}", pascal_case(&ident.to_string()));
            quote! { #variant }
        })
        .collect();

    // Conditional Validate derive
    let validate_derive = if has_validation {
        quote! { #[derive(::autumn_web::reexports::validator::Validate)] }
    } else {
        quote! {}
    };

    // #1778: the statement that validates the effective merged model inside
    // `from_patch` (existing row plus patch). Because `after` is a concrete `#name`
    // and not `Patch<T>`, the model's `#[validate(...)]` rules run against real
    // values, so the validators that hit E0119 coherence walls on `Patch<T>` (`ip` on
    // `Option`, `does_not_contain`) and the cross-field ones (`custom`, `must_match`,
    // `nested`) are all enforced on the update path, returning the same 422 field-error
    // map as create. `nested` still carries its own `ValidateExt` hazard here — see
    // `NON_PATCH_VALIDATORS`'s doc comment (#1751). Runs before the `before_update`
    // hook, mirroring create. Emitted only when the model declares validation.
    let merged_validate_stmt = if has_validation {
        quote! {
            {
                #[allow(unused_imports)]
                use ::autumn_web::validation::{
                    MaybeValidateFallback as _, MaybeValidateViaValidator as _,
                };
                (&::autumn_web::validation::MaybeValidate(&after)).autumn_maybe_validate()?;
            }
        }
    } else {
        quote! {}
    };

    // #1654: a field's generated type -- the taint wrapper for a
    // `#[classified]` column, the declared type otherwise. Everything that
    // touches the field has to agree with the struct definition, so it goes
    // through this.
    let model_field_ty = |f: &Field| -> TokenStream {
        let ty = &f.ty;
        classified_marker_for(f).map_or_else(
            || quote! { #ty },
            |marker| quote! { ::autumn_web::classify::Classified<#ty, #marker> },
        )
    };

    // Build merge arms for `from_patch` (applies Patch fields onto a cloned model)
    let mut merge_arms: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = named(f);
            let is_option = is_option_type(&f.ty);
            if is_option {
                quote! {
                    match &patch.#ident {
                        ::autumn_web::hooks::Patch::Set(v) => after.#ident = v.clone(),
                        ::autumn_web::hooks::Patch::Clear => after.#ident = None,
                        ::autumn_web::hooks::Patch::Unchanged => {}
                    }
                }
            } else {
                quote! {
                    match &patch.#ident {
                        ::autumn_web::hooks::Patch::Set(v) => after.#ident = v.clone(),
                        ::autumn_web::hooks::Patch::Clear => {
                            return Err(::autumn_web::AutumnError::bad_request_msg(
                                format!("Cannot clear non-nullable field `{}`", stringify!(#ident))
                            ));
                        }
                        ::autumn_web::hooks::Patch::Unchanged => {}
                    }
                }
            }
        })
        .collect();
    // For #[lock_version] fields, from_patch always increments the version in
    // `after` by one — the client-supplied patch.{field} is the expected
    // (before) version; the repository validates it and the changeset carries
    // the incremented value into the DB.
    if let Some(lv_field) = lock_version_field {
        let ident = named(lv_field);
        merge_arms.push(quote! {
            after.#ident = current.#ident.wrapping_add(1);
        });
    }

    // Build per-field DraftField accessor method signatures (for the trait)
    let draft_accessor_sigs: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = named(f);
            let ty = model_field_ty(f);
            quote! {
                fn #ident(&mut self) -> ::autumn_web::hooks::DraftField<'_, #ty>;
            }
        })
        .collect();

    // Build per-field DraftField accessor method implementations
    let draft_accessors: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = named(f);
            let ty = model_field_ty(f);
            quote! {
                fn #ident(&mut self) -> ::autumn_web::hooks::DraftField<'_, #ty> {
                    ::autumn_web::hooks::DraftField::new(&self.before.#ident, &mut self.after.#ident)
                }
            }
        })
        .collect();

    // Trait name for draft extension methods
    let draft_ext_name = format_ident!("{name}DraftExt");

    let column_count = all_fields.len();
    let new_column_count = fields_for_new.len();

    // Build Diesel-compatible changeset bridge (private struct with Option<T> fields)
    // (`changeset_name` is bound earlier so the redacting Debug impl can use it.)

    let tenant_id_field = all_fields
        .iter()
        .find(|f| f.ident.as_ref().is_some_and(|id| id == "tenant_id"))
        .copied();

    // `__autumn_preload_retain` applies this model's read scoping, in memory, to rows
    // loaded by another model's `preload`, so eager-loaded associations hide the same
    // rows the model's repository finders do. It is built from the model's own field
    // set, which the loading model cannot see: soft-delete drops `deleted_at IS NOT
    // NULL`, and tenant scoping keeps only rows matching the ambient `CURRENT_TENANT`
    // when one is set.
    //
    // Do not add an `if rows.is_empty() { return Ok(rows); }` early return ahead of the
    // tenant check below. Many-to-many preload loaders (`through =`) call
    // `__autumn_preload_retain(Vec::new())` as a fail-closed parity probe, precisely to
    // get the "no tenant context" error even when their join returns zero rows. An
    // empty-input early return would skip that check and break tenant isolation for a
    // whole class of m2m preloads. See
    // `preload_retain_empty_rows_still_fails_closed_without_tenant` below.
    let deleted_at_field = all_fields
        .iter()
        .find(|f| f.ident.as_ref().is_some_and(|id| id == "deleted_at"))
        .copied();
    // Soft-delete retain. Gated at *runtime* on the model's repository being
    // declared `soft_delete` (via the inherent override of
    // `AutumnPreloadScopeExt::__autumn_repo_soft_delete_scope`), so a model that
    // merely *has* a `deleted_at` column (e.g. audit/history) but whose
    // repository is not `soft_delete` is left unfiltered — matching its
    // finders. The field check below is only the compile-time column guard.
    let soft_delete_retain = match deleted_at_field {
        Some(f) if is_option_type(&f.ty) => quote! {
            if <Self>::__autumn_repo_soft_delete_scope() {
                rows.retain(|__r| ::core::option::Option::is_none(&__r.deleted_at));
            }
        },
        _ => quote! {},
    };
    // Tenant retain. Gated at runtime on the repository being `tenant_scoped`
    // (inherent override of `__autumn_repo_tenant_scope`) AND not running under
    // `across_tenants()` (the ambient `preload_across_tenants()` flag a
    // repository's `preload` publishes). Field presence is only the column
    // guard; a `tenant_id` column without a `tenant_scoped` repository stays
    // unfiltered, matching finders.
    let tenant_retain = tenant_id_field.as_ref().map_or_else(
        || quote! {},
        |f| {
            let cmp = if is_option_type(&f.ty) {
                quote! { __r.tenant_id.as_ref().map(::core::convert::AsRef::<str>::as_ref) == ::core::option::Option::Some(__t.as_str()) }
            } else {
                quote! { __r.tenant_id == __t }
            };
            quote! {
                if <Self>::__autumn_repo_tenant_scope()
                    && !::autumn_web::preload::preload_across_tenants()
                {
                    match ::autumn_web::__private::current_tenant_string()
                    {
                        ::core::option::Option::Some(__t) => {
                            rows.retain(|__r| #cmp);
                        }
                        // Fail closed, exactly like a tenant-scoped finder:
                        // never attach cross-tenant rows when tenant context is
                        // missing (job/admin path that lost the tenant, etc.).
                        ::core::option::Option::None => {
                            return ::core::result::Result::Err(
                                ::autumn_web::AutumnError::internal_server_error_msg(
                                    "Query scoped to tenant, but no tenant context was established"
                                )
                            );
                        }
                    }
                }
            }
        },
    );
    let preload_scope_in_scope = if deleted_at_field.is_some() || tenant_id_field.is_some() {
        // Bring the default-`false` trait into scope so `Self::…scope()`
        // resolves to the blanket default when the repository macro emitted no
        // inherent override (inherent wins when it exists).
        quote! { use ::autumn_web::preload::AutumnPreloadScopeExt as _; }
    } else {
        quote! {}
    };
    let preload_retain_rows = if deleted_at_field.is_some() || tenant_id_field.is_some() {
        quote! { mut rows }
    } else {
        quote! { rows }
    };
    let preload_retain_impl = quote! {
        impl #name {
            /// Apply this model's repository read scoping (tenant isolation +
            /// soft-delete) to rows loaded by another model's `preload`, so
            /// preloaded associations hide the same rows the model's finders
            /// do. Gated on the repository's `tenant_scoped`/`soft_delete`
            /// config (see `AutumnPreloadScopeExt`); identity for models whose
            /// repository opts out (or has no `tenant_id`/`deleted_at`). Fails
            /// closed — like a tenant-scoped finder — when the target is
            /// tenant-scoped but no tenant context is set.
            #[doc(hidden)]
            pub fn __autumn_preload_retain(
                #preload_retain_rows: ::std::vec::Vec<Self>,
            ) -> ::autumn_web::AutumnResult<::std::vec::Vec<Self>> {
                #preload_scope_in_scope
                #soft_delete_retain
                #tenant_retain
                ::core::result::Result::Ok(rows)
            }

            /// Per-row sibling of `__autumn_preload_retain`, applying the
            /// identical scoping rules to a single row. Used by many-to-many
            /// (`through =`) preload loaders, which pair each child row with
            /// its parent key before grouping and so can't run a batch
            /// `Vec<Self>::retain` without losing that pairing. Takes `row`
            /// by value (no `Clone` bound needed) and hands it back on
            /// `Some` when it passes scoping. Delegates to
            /// `__autumn_preload_retain` (a single-row batch) rather than
            /// re-deriving the soft-delete/tenant predicates, so the two
            /// can never drift apart.
            #[doc(hidden)]
            pub fn __autumn_preload_keep(
                row: Self,
            ) -> ::autumn_web::AutumnResult<::core::option::Option<Self>> {
                let mut __kept = <Self>::__autumn_preload_retain(::std::vec![row])?;
                ::core::result::Result::Ok(__kept.pop())
            }
        }
    };

    let new_tenant_id_field = fields_for_new
        .iter()
        .find(|f| f.ident.as_ref().is_some_and(|id| id == "tenant_id"));
    let new_has_tenant_id = new_tenant_id_field.is_some();

    let can_set_tenant_id_impl = new_tenant_id_field.map_or_else(
        || {
            quote! {
                impl ::autumn_web::repository::CanSetTenantId for #changeset_name {
                    fn set_tenant_id(&mut self, _t: ::std::string::String) {}
                }
            }
        },
        |f| {
            let val = if is_option_type(&f.ty) {
                quote! { ::core::option::Option::Some(::core::option::Option::Some(::core::convert::Into::into(t))) }
            } else {
                quote! { ::core::option::Option::Some(::core::convert::Into::into(t)) }
            };
            quote! {
                impl ::autumn_web::repository::CanSetTenantId for #changeset_name {
                    fn set_tenant_id(&mut self, t: ::std::string::String) {
                        self.tenant_id = #val;
                    }
                }
            }
        },
    );

    let model_tenant_id_meta_impl = tenant_id_field.as_ref().map_or_else(
        || {
            quote! {
                impl ::autumn_web::tenancy::ModelTenantIdMeta for #new_name {
                    const HAS_MANUAL_TENANT_ID: bool = false;
                    fn try_set_tenant_id(&mut self, _tenant_id: &str) {}
                }
                impl ::autumn_web::tenancy::ModelTenantIdMeta for #name {
                    const HAS_MANUAL_TENANT_ID: bool = false;
                    fn try_set_tenant_id(&mut self, _tenant_id: &str) {}
                }
            }
        },
        |f| {
            let is_option = is_option_type(&f.ty);
            let set_field = if is_option {
                quote! { self.tenant_id = ::core::option::Option::Some(::core::convert::From::from(tenant_id)); }
            } else {
                quote! { self.tenant_id = ::core::convert::From::from(tenant_id); }
            };

            let new_set_field = if new_has_tenant_id {
                set_field.clone()
            } else {
                quote! {}
            };

            quote! {
                impl ::autumn_web::tenancy::ModelTenantIdMeta for #new_name {
                    const HAS_MANUAL_TENANT_ID: bool = #new_has_tenant_id;
                    fn try_set_tenant_id(&mut self, tenant_id: &str) {
                        #new_set_field
                    }
                }
                impl ::autumn_web::tenancy::ModelTenantIdMeta for #name {
                    const HAS_MANUAL_TENANT_ID: bool = true;
                    fn try_set_tenant_id(&mut self, tenant_id: &str) {
                        #set_field
                    }
                }
            }
        },
    );

    let mut upsert_columns: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = named(f);
            quote! {
                #table_ident::#ident.eq(::autumn_web::reexports::diesel::upsert::excluded(#table_ident::#ident))
            }
        })
        .collect();

    if upsert_columns.is_empty() {
        upsert_columns.push(quote! {
            #table_ident::#pk_column_ident.eq(::autumn_web::reexports::diesel::upsert::excluded(#table_ident::#pk_column_ident))
        });
    }

    if let Some(lv_field) = lock_version_field {
        let ident = named(lv_field);
        upsert_columns.push(quote! {
            #table_ident::#ident.eq(#table_ident::#ident + 1)
        });
    }

    let mut upsert_types: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = named(f);
            quote! {
                ::autumn_web::reexports::diesel::dsl::Eq<
                    #table_ident::#ident,
                    ::autumn_web::reexports::diesel::upsert::Excluded<#table_ident::#ident>
                >
            }
        })
        .collect();

    if upsert_types.is_empty() {
        upsert_types.push(quote! {
            ::autumn_web::reexports::diesel::dsl::Eq<
                #table_ident::#pk_column_ident,
                ::autumn_web::reexports::diesel::upsert::Excluded<#table_ident::#pk_column_ident>
            >
        });
    }

    if let Some(lv_field) = lock_version_field {
        let ident = named(lv_field);
        let ty = &lv_field.ty;
        upsert_types.push(quote! {
            ::autumn_web::reexports::diesel::dsl::Eq<
                #table_ident::#ident,
                ::autumn_web::reexports::diesel::helper_types::Add<
                    #table_ident::#ident,
                    ::autumn_web::reexports::diesel::expression::bound::Bound<
                        <#table_ident::#ident as ::autumn_web::reexports::diesel::Expression>::SqlType,
                        #ty
                    >
                >
            >
        });
    }

    let has_tenant_id = tenant_id_field.is_some();
    let execute_upsert_body = if has_tenant_id {
        lock_version_field.map_or_else(
            || quote! {
                if let ::core::option::Option::Some(t) = tenant_id {
                    let stmt = ::autumn_web::reexports::diesel::query_dsl::methods::FilterDsl::filter(stmt, #table_ident::tenant_id.eq(t.to_string()));
                    stmt.get_results::<Self>(conn).await
                } else {
                    stmt.get_results::<Self>(conn).await
                }
            },
            |lv_field| {
                let lv_ident = named(lv_field);
                quote! {
                    let lv_cond = #table_ident::#lv_ident.eq(::autumn_web::reexports::diesel::pg::upsert::excluded(#table_ident::#lv_ident));
                    if let ::core::option::Option::Some(t) = tenant_id {
                        let stmt = ::autumn_web::reexports::diesel::query_dsl::methods::FilterDsl::filter(stmt, lv_cond.and(#table_ident::tenant_id.eq(t.to_string())));
                        stmt.get_results::<Self>(conn).await
                    } else {
                        let stmt = ::autumn_web::reexports::diesel::query_dsl::methods::FilterDsl::filter(stmt, lv_cond);
                        stmt.get_results::<Self>(conn).await
                    }
                }
            },
        )
    } else {
        lock_version_field.map_or_else(
            || quote! {
                stmt.get_results::<Self>(conn).await
            },
            |lv_field| {
                let lv_ident = named(lv_field);
                quote! {
                    let lv_cond = #table_ident::#lv_ident.eq(::autumn_web::reexports::diesel::pg::upsert::excluded(#table_ident::#lv_ident));
                    let stmt = ::autumn_web::reexports::diesel::query_dsl::methods::FilterDsl::filter(stmt, lv_cond);
                    stmt.get_results::<Self>(conn).await
                }
            },
        )
    };

    // SQLite counterpart of `#execute_upsert_body`: the per-row loop body that builds
    // one `INSERT … ON CONFLICT(id) DO UPDATE …`, applies the same tenant and
    // lock-version `DO UPDATE … WHERE` refinements Postgres uses — SQLite's `ON
    // CONFLICT DO UPDATE` supports a `WHERE` clause — runs it, and pushes any RETURNING
    // row (#1996, PR #2021). Matching Postgres's WHERE is load-bearing twice over:
    //   * tenant isolation (security): the conflict target is `id` alone and the shared
    //     set-clause (`__autumn_upsert_set`) writes `tenant_id`, so without `WHERE
    //     tenant_id = <current>` an id owned by another tenant would be moved into the
    //     caller's tenant. With the predicate the DO UPDATE does not fire for a
    //     cross-tenant id: the row is left untouched and drops out of RETURNING.
    //   * optimistic locking: `WHERE lock_version = excluded.lock_version` leaves a
    //     stale-version row untouched, dropping it from RETURNING.
    // A dropped row yields no RETURNING output, so per-row `get_result` returns
    // `Error::NotFound` and `.optional()?` maps that to `None`, leaving the row absent
    // from the returned Vec — exactly as Postgres's `get_results` omits filtered rows.
    // The caller's fail-closed reconciliation then behaves identically on both backends.
    let execute_upsert_body_sqlite = {
        let build_stmt = quote! {
            let stmt = ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                .values(__autumn_row)
                .on_conflict(#table_ident::#pk_column_ident)
                .do_update()
                .set(Self::__autumn_upsert_set())
                // #2854: explicit column list — never rely on physical column
                // order when decoding the RETURNING row into `Self`.
                .returning(Self::as_select());
        };
        if has_tenant_id {
            lock_version_field.map_or_else(
                || quote! {
                    #build_stmt
                    let __autumn_r = if let ::core::option::Option::Some(t) = tenant_id {
                        ::autumn_web::reexports::diesel::query_dsl::methods::FilterDsl::filter(stmt, #table_ident::tenant_id.eq(t.to_string()))
                            .get_result::<Self>(conn)
                            .await
                            .optional()?
                    } else {
                        stmt.get_result::<Self>(conn).await.optional()?
                    };
                    if let ::core::option::Option::Some(__autumn_r) = __autumn_r {
                        __autumn_upserted.push(__autumn_r);
                    }
                },
                |lv_field| {
                    let lv_ident = named(lv_field);
                    quote! {
                        #build_stmt
                        let lv_cond = #table_ident::#lv_ident.eq(::autumn_web::reexports::diesel::upsert::excluded(#table_ident::#lv_ident));
                        let __autumn_r = if let ::core::option::Option::Some(t) = tenant_id {
                            ::autumn_web::reexports::diesel::query_dsl::methods::FilterDsl::filter(stmt, lv_cond.and(#table_ident::tenant_id.eq(t.to_string())))
                                .get_result::<Self>(conn)
                                .await
                                .optional()?
                        } else {
                            ::autumn_web::reexports::diesel::query_dsl::methods::FilterDsl::filter(stmt, lv_cond)
                                .get_result::<Self>(conn)
                                .await
                                .optional()?
                        };
                        if let ::core::option::Option::Some(__autumn_r) = __autumn_r {
                            __autumn_upserted.push(__autumn_r);
                        }
                    }
                },
            )
        } else {
            lock_version_field.map_or_else(
                || quote! {
                    #build_stmt
                    let __autumn_r = stmt.get_result::<Self>(conn).await.optional()?;
                    if let ::core::option::Option::Some(__autumn_r) = __autumn_r {
                        __autumn_upserted.push(__autumn_r);
                    }
                },
                |lv_field| {
                    let lv_ident = named(lv_field);
                    quote! {
                        #build_stmt
                        let lv_cond = #table_ident::#lv_ident.eq(::autumn_web::reexports::diesel::upsert::excluded(#table_ident::#lv_ident));
                        let __autumn_r = ::autumn_web::reexports::diesel::query_dsl::methods::FilterDsl::filter(stmt, lv_cond)
                            .get_result::<Self>(conn)
                            .await
                            .optional()?;
                        if let ::core::option::Option::Some(__autumn_r) = __autumn_r {
                            __autumn_upserted.push(__autumn_r);
                        }
                    }
                },
            )
        }
    };

    // Field-by-field equality, shared by `__autumn_correlate_model` (two models)
    // and `__autumn_correlate_new` (a `New*` input against a persisted model).
    // #1654: one expression serves both because the write struct carries the
    // same taint wrapper as the model, so the two sides always have the same
    // field types. Comparing `Classified` to `Classified` also keeps the
    // correlation off the release path -- unwrapping either side to compare
    // would be an unrecorded release.
    let compare_fields = fields_for_new.iter().map(|f| {
        let ident = &f.ident;
        quote! { input.#ident == record.#ident }
    });
    let compare_expr = if fields_for_new.is_empty() {
        quote! { true }
    } else {
        quote! { #(#compare_fields)&&* }
    };

    let mut changeset_fields: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = &f.ident;
            let ty = &f.ty;
            // For both nullable and non-nullable columns, Diesel's AsChangeset
            // treats Option<T> as "skip if None, set if Some". For nullable
            // columns (Option<Inner>), this becomes Option<Option<Inner>> which
            // also handles "set to NULL" via Some(None).
            //
            // For encrypted columns the inner value is routed through the AEAD
            // wrapper via `serialize_as` (Diesel maps the `Option` skip itself),
            // so updates write ciphertext while the API stays plaintext.
            let enc = encrypted_wrapper_path(
                parse_field_encrypted_mode(f).unwrap_or(EncryptedMode::None),
            )
            .map(|w| quote! { #[diesel(serialize_as = #w)] });
            // #1654: the changeset is built from `UpdateX`'s `Patch` values, so
            // it holds the wrapper too and writes through the opaque Diesel
            // column type -- the same round trip the read struct uses, and the
            // only conversion out of `Classified` that is not a declassification.
            let (changeset_ty, classified_diesel) = classified_marker_for(f).map_or_else(
                || (quote! { #ty }, quote! {}),
                |marker| {
                    (
                        quote! { ::autumn_web::classify::Classified<#ty, #marker> },
                        classified_serialize_as(marker),
                    )
                },
            );
            // A time column binds through its `autumn_web::db` wrapper; for
            // the outer `Option`, Diesel applies the wrapper to the value
            // inside it, so the wrapper follows the column's own type.
            let time_diesel = time_column_diesel_attr(ty, false);
            quote! { #enc #classified_diesel #time_diesel pub #ident: Option<#changeset_ty> }
        })
        .collect();
    // The lock_version column must be in the changeset so the UPDATE can
    // atomically bump it to current+1.
    if let Some(lv_field) = lock_version_field {
        let ident = &lv_field.ident;
        let ty = &lv_field.ty;
        changeset_fields.push(quote! { pub #ident: Option<#ty> });
    }

    let mut changeset_conversions: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = named(f);
            let is_option = is_option_type(&f.ty);
            if is_option {
                // For nullable fields: Set(v) -> Some(v), Clear -> Some(None), Unchanged -> None
                quote! {
                    #ident: match &self.#ident {
                        ::autumn_web::hooks::Patch::Set(v) => Some(v.clone()),
                        ::autumn_web::hooks::Patch::Clear => Some(None),
                        ::autumn_web::hooks::Patch::Unchanged => None,
                    }
                }
            } else {
                // For non-nullable fields: Set(v) -> Some(v), Unchanged -> None, Clear -> panic
                quote! {
                    #ident: match &self.#ident {
                        ::autumn_web::hooks::Patch::Set(v) => Some(v.clone()),
                        ::autumn_web::hooks::Patch::Clear => {
                            panic!("Cannot clear non-nullable field `{}`", stringify!(#ident));
                        }
                        ::autumn_web::hooks::Patch::Unchanged => None,
                    }
                }
            }
        })
        .collect();
    // The lock_version field in UpdateX holds the version the client expects;
    // the changeset always sets it to current+1 (wrapping to avoid overflow).
    if let Some(lv_field) = lock_version_field {
        let ident = named(lv_field);
        changeset_conversions.push(quote! {
            #ident: Some(self.#ident.wrapping_add(1))
        });
    }

    // ── Factory builder ────────────────────────────────────────
    // PK ident/type used for __autumn_pk() — fall back to a dummy `id: i64` if
    // no PK can be detected (the factory will fail to compile at the call site,
    // which is a better diagnostic than a macro panic).
    let (pk_id, pk_ty): (&syn::Ident, &syn::Type) = pk_field_for_factory.unwrap_or_else(|| {
        // Dummy values — unreachable for well-formed models, which always
        // have at least one i32/i64 field or an explicit #[id] annotation.
        panic!("#[model]: could not detect primary-key field for factory generation")
    });

    let model_primary_key_impl = quote! {
        impl ::autumn_web::repository::ModelPrimaryKey for #name {
            type IdType = #pk_ty;
            fn primary_key_value(&self) -> Self::IdType {
                ::core::clone::Clone::clone(&self.#pk_id)
            }
        }
    };

    // Whether any factory field is an association (drives depth-check generation).
    let has_assoc_fields = fields_for_new
        .iter()
        .any(|f| factory_assoc_type(f).is_some());

    // Factory struct fields.
    // - Normal fields:  `pub {ident}: {ty}`
    // - Assoc fields:   `pub {ident}: Option<{ty}>` (None = auto-create on create())
    let factory_struct_fields: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = &f.ident;
            let ty = &f.ty;
            if factory_assoc_type(f).is_some() {
                quote! { pub #ident: ::core::option::Option<#ty> }
            } else {
                // #2373: the factory field is `pub` and lives for the whole
                // builder chain, so a bare `String` here was a way around the
                // guarantee entirely -- `Customer::factory().email` could be
                // moved into a serializable view with no boundary and no audit
                // record. Classifying only at `build()` time was too late. The
                // factory is emitted in every build, not just test ones.
                let field_ty = model_field_ty(f);
                quote! { pub #ident: #field_ty }
            }
        })
        .collect();

    // Default impl.
    // - Normal fields:  `{ident}: Default::default()`
    // - Assoc fields:   `{ident}: None`
    let factory_default_fields: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = &f.ident;
            if factory_assoc_type(f).is_some() {
                quote! { #ident: ::core::option::Option::None }
            } else {
                quote! { #ident: ::core::default::Default::default() }
            }
        })
        .collect();

    // Per-field setter methods.
    // - Normal fields:  `pub fn {ident}(mut self, val: impl Into<T>) -> Self`
    // - Assoc fields:   same setter (stores `Some(val.into())`), PLUS
    //                   `pub fn {assoc_snake}(mut self, val: &AssocType) -> Self`
    //                   that extracts `.id` from a pre-built instance.
    let factory_setters: Vec<TokenStream> = fields_for_new
        .iter()
        .flat_map(|f| {
            let ident = named(f);
            let ty = &f.ty;
            // The field-name string recorded in `__autumn_set` when this setter
            // runs, so `.fake()` skips explicitly-set fields. Must match the
            // string used by the build/create fake bindings below.
            let field_lit = ident.to_string();

            factory_assoc_type(f).map_or_else(
                // Normal field: a single setter that assigns directly.
                || {
                    // #2373: the setter keeps its `impl Into<#ty>` bound over the
                    // declared type and classifies inside. Binding it to the wrapper
                    // would break every `.email("ada@example.com")` call, because
                    // `Classified<String, F>` converts only from `String`, not from
                    // `&str`, and a blanket `From<U: Into<T>>` would overlap the
                    // existing `From<T>`. Taking plaintext in is not a release, so the
                    // setter is the right place to wrap: the value is classified from
                    // the moment it is stored, and callers are unaffected.
                    let store = if classified_marker_for(f).is_some() {
                        quote! { ::autumn_web::classify::Classified::new(val.into()) }
                    } else {
                        quote! { val.into() }
                    };
                    vec![quote! {
                        #[must_use]
                        pub fn #ident(mut self, val: impl ::core::convert::Into<#ty>) -> Self {
                            self.#ident = #store;
                            self.__autumn_set.insert(#field_lit);
                            self
                        }
                    }]
                },
                // Assoc field: two setters — explicit id and pre-built instance.
                |assoc_type| {
                    let explicit_setter = quote! {
                        #[must_use]
                        pub fn #ident(mut self, val: impl ::core::convert::Into<#ty>) -> Self {
                            self.#ident = ::core::option::Option::Some(val.into());
                            self.__autumn_set.insert(#field_lit);
                            self
                        }
                    };
                    // Name derived from the field ident by stripping the `_id` suffix:
                    // `user_id` → `.user()`, `author_id` → `.author()`.
                    let field_str = ident.to_string();
                    let assoc_snake = if field_str.ends_with("_id") {
                        format_ident!("{}", &field_str[..field_str.len() - 3])
                    } else {
                        format_ident!("{}_assoc", field_str)
                    };
                    let pre_built_setter = quote! {
                        /// Override the association with a pre-built instance.
                        /// Extracts the primary key so no additional DB insert is performed on `create()`.
                        #[must_use]
                        pub fn #assoc_snake(mut self, val: &#assoc_type) -> Self {
                            self.#ident = ::core::option::Option::Some(val.__autumn_pk());
                            self.__autumn_set.insert(#field_lit);
                            self
                        }
                    };
                    vec![explicit_setter, pre_built_setter]
                },
            )
        })
        .collect();

    // Per-field value bindings for non-assoc fields, honoring `.fake()`.
    //
    // In `.fake()` mode, a field not explicitly set via its setter draws a fake value
    // inferred from the field name and type; otherwise the value already stored on the
    // factory is used. Each binding is a `let {ident} = …;`, so both `build()` and
    // `create()` can construct the record with struct shorthand.
    //
    // `.clone()`, rather than moving `self.{ident}`, is required because the fake
    // branch reads `self.__autumn_fake`/`self.__autumn_set` and the value is only
    // conditionally consumed. All `NewX` field types are `Clone`.
    let factory_value_bindings: Vec<TokenStream> = fields_for_new
        .iter()
        .filter(|f| factory_assoc_type(f).is_none())
        .map(|f| {
            let ident = named(f);
            let field_lit = ident.to_string();
            // #2373: the stored field is now the wrapper, but `fake_expr_for_field`
            // yields a plain value, so the generated side is classified to match.
            let fake_wrap = |expr: TokenStream| -> TokenStream {
                if classified_marker_for(f).is_some() {
                    quote! { ::autumn_web::classify::Classified::new(#expr) }
                } else {
                    expr
                }
            };
            fake_expr_for_field(ident, &f.ty, field_decimal_shape(f)).map_or_else(
                // No fake expression available for this type: leave the value
                // as-is (its Default when `.fake()` was requested).
                || {
                    quote! {
                        let #ident = ::core::clone::Clone::clone(&self.#ident);
                    }
                },
                |fake_expr| {
                    let fake_expr = fake_wrap(fake_expr);
                    quote! {
                        let #ident = if self.__autumn_fake
                            && !self.__autumn_set.contains(#field_lit)
                        {
                            #fake_expr
                        } else {
                            ::core::clone::Clone::clone(&self.#ident)
                        };
                    }
                },
            )
        })
        .collect();

    // build(): assoc fields resolve to their supplied value or `Default`.
    let build_assoc_bindings: Vec<TokenStream> = fields_for_new
        .iter()
        .filter_map(|f| {
            factory_assoc_type(f)?;
            let ident = named(f);
            Some(quote! {
                let #ident = self.#ident.unwrap_or_default();
            })
        })
        .collect();

    // create() — auto-resolve assoc fields, then insert.
    //
    // For each assoc field, bind `{ident}` to either the supplied value or an
    // auto-created associated model's primary key.
    //
    // A task-local depth counter guards against cyclic associations: if the
    // chain exceeds 32 levels the factory panics with a clear message rather than
    // overflowing the stack.
    let create_assoc_bindings: Vec<TokenStream> = fields_for_new
        .iter()
        .filter_map(|f| {
            let assoc_type = factory_assoc_type(f)?;
            let ident = named(f);
            Some(quote! {
                let #ident = match self.#ident {
                    ::core::option::Option::Some(id) => id,
                    ::core::option::Option::None => {
                        #assoc_type::factory().create(pool).await.__autumn_pk()
                    }
                };
            })
        })
        .collect();

    // Struct-shorthand field list for `NewX { … }` (local bindings named to match).
    // #2373: the factory now stores the wrapper, so the binding already has the
    // write struct's field type and no conversion is needed here.
    let new_construct_fields: Vec<TokenStream> = fields_for_new
        .iter()
        .map(|f| {
            let ident = named(f);
            quote! { #ident }
        })
        .collect();

    let table_name_lit = table_ident.to_string();
    // create() inner body — shared by both the assoc and non-assoc paths.
    let create_inner_body = quote! {
        use ::autumn_web::reexports::diesel::prelude::*;
        use ::autumn_web::reexports::diesel_async::RunQueryDsl;

        // #2319: the factory insert records no ledger revision. Refuse before
        // any association row is created, so a refusal writes nothing.
        if let ::core::result::Result::Err(err) =
            ::autumn_web::ledger::refuse_out_of_band_write(#table_name_lit, "factory")
        {
            panic!("factory: {err}");
        }

        #(#factory_value_bindings)*
        #(#create_assoc_bindings)*

        let new_record = #new_name {
            #(#new_construct_fields,)*
        };
        let mut conn = pool
            .get()
            .await
            .expect("factory: failed to acquire db connection");
        ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
            // Owned (not `&new_record`): encrypted columns route through diesel
            // `serialize_as`, which consumes the value, so `Insertable` is only
            // implemented for the owned record. Owned also works for plain models.
            .values(new_record)
            .returning(#name::as_returning())
            .get_result(&mut *conn)
            .await
            .expect("factory: insert failed")
    };

    // create() — insert via Diesel and return the persisted model.
    //
    // For models with #[factory_assoc] fields, the body is wrapped in a
    // `tokio::task_local` scope so the depth counter is maintained correctly
    // when the future migrates between worker threads (work-stealing runtimes).
    // Thread-local storage would corrupt the counter across await points.
    let factory_create_method = if has_assoc_fields {
        quote! {
            /// Insert a record built from this factory into the database and return
            /// the fully-populated model (with server-assigned primary key).
            ///
            /// Fields annotated with `#[factory_assoc(Type)]` are auto-created via
            /// `Type::factory().create(pool).await` when no explicit value was set.
            /// Supply a pre-built instance with the `.{type_snake}(instance)` setter
            /// to skip the extra insert.
            ///
            /// Panics if the insert fails, if the table is ledgered (#2319), or if a cyclic association chain is detected
            /// (depth > 32).
            pub async fn create(
                self,
                pool: &::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
                    ::autumn_web::RuntimeConnection,
                >,
            ) -> #name {
                let __depth = ::autumn_web::__private::FACTORY_DEPTH
                    .try_with(|d| d + 1)
                    .unwrap_or(1_u32);
                assert!(
                    __depth <= 32,
                    "factory `{}`: cyclic #[factory_assoc] chain exceeds depth 32 — \
                     break the cycle by supplying a pre-built instance via a pre-built setter.",
                    stringify!(#name),
                );
                ::autumn_web::__private::FACTORY_DEPTH
                    .scope(__depth, async move { #create_inner_body })
                    .await
            }
        }
    } else {
        quote! {
            /// Insert a record built from this factory into the database and return
            /// the fully-populated model (with server-assigned primary key).
            ///
            /// Panics if the insert fails, or if the table is ledgered (#2319).
            pub async fn create(
                self,
                pool: &::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
                    ::autumn_web::RuntimeConnection,
                >,
            ) -> #name {
                #create_inner_body
            }
        }
    };

    // create_many() — persist `count` records, cloning the factory per row so
    // each iteration takes the same create() path. Under `.fake()`, every row
    // re-draws its fake fields, yielding distinct rows (and distinct DB-assigned
    // primary keys). Mirrors `create`'s signature exactly (returns Vec<#name>).
    let factory_create_many_method = quote! {
        /// Insert `count` records built from this factory and return them.
        ///
        /// The factory is cloned for each row, so with `.fake()` each record
        /// gets freshly-generated field values. Without `.fake()` the records
        /// are identical apart from database-assigned primary keys.
        ///
        /// Panics if any insert fails.
        pub async fn create_many(
            self,
            count: usize,
            pool: &::autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
                ::autumn_web::RuntimeConnection,
            >,
        ) -> ::std::vec::Vec<#name> {
            let mut out = ::std::vec::Vec::with_capacity(count);
            for _ in 0..count {
                out.push(::core::clone::Clone::clone(&self).create(pool).await);
            }
            out
        }
    };

    // ── Optimistic-lock helper bodies ──────────────────────────────────────
    // Generate the bodies for the two hidden lock-version methods.
    // For models without #[lock_version] both bodies return `None` so the
    // repository macro can call them unconditionally.
    let lock_version_actual_body: TokenStream = lock_version_field.map_or_else(
        || quote! { ::core::option::Option::None },
        |lv_field| {
            let ident = named(lv_field);
            quote! { ::core::option::Option::Some(self.#ident as i64) }
        },
    );

    let lock_version_expected_body: TokenStream = lock_version_field.map_or_else(
        || quote! { ::core::option::Option::None },
        |lv_field| {
            let ident = named(lv_field);
            quote! { ::core::option::Option::Some(self.#ident as i64) }
        },
    );

    // Generate `pub fn etag(&self) -> ::autumn_web::etag::ETag` only when the
    // model carries a `#[lock_version]` field.  For models without one, the
    // method is omitted entirely — it would be meaningless.
    let etag_method: TokenStream = lock_version_field.map_or_else(
        || quote! {},
        |lv_field| {
            let ident = named(lv_field);
            quote! {
                /// Derive an ETag from this model's lock version.
                ///
                /// Use with `autumn_web::etag::fresh_when` for one-liner
                /// conditional-GET support:
                ///
                /// ```rust,ignore
                /// let fw = fresh_when(&headers, post.etag());
                /// Ok(fw.or(html! { ... }))
                /// ```
                ///
                /// The ETag is deterministic: same `lock_version` ⇒ same ETag
                /// on every replica, with no dependence on wall clock or RNG.
                #[inline]
                pub fn etag(&self) -> ::autumn_web::etag::ETag {
                    ::autumn_web::etag::IntoETag::into_etag(self.#ident as i64)
                }
            }
        },
    );

    // Compute schema bodies for OpenApiSchema impls.
    // all_fields is Vec<&Field>; the schema emitters expect &[&&Field].
    // Thread the container `#[serde(rename_all)]` rule so the advertised schema
    // property names match the wire names the (de)serialized struct uses.
    let schema_rename_all_rule = serde_rename_all_serialize_rule(outer_attrs);
    let schema_rename_all_rule = schema_rename_all_rule.as_deref();
    let all_field_refs: Vec<&&Field> = all_fields.iter().collect();
    // #1654: a classified column has no `Serialize` impl, so it can never appear
    // in a JSON body. Advertising it in the read schema would document a property
    // no response can carry. The write schemas keep it: a client still *sets* it.
    //
    // #802: the same is true of a field hidden from JSON — `#[private]`, or
    // `#[encrypted]` without `admin_visible`. Those get `skip_serializing`
    // injected below, so a response never carries them either. This filter did
    // not matter while the read schema went unregistered and every model
    // resolved to an opaque placeholder; now that `#[model]` advertises itself,
    // omitting it would mark always-absent fields `required` (a strict client
    // fails to deserialize every response) and publish the names of private and
    // encrypted columns in the contract. Write schemas keep them: they are only
    // skipped on the way OUT, and a client still sets them.
    // An explicit `#[serde(skip)]` / `#[serde(skip_serializing)]` the author
    // wrote is exactly as absent from a response as the two cases above, and
    // `field_already_skips_serialization` is the predicate that already knows
    // it — consult it rather than re-deriving the answer.
    let serializable_field_refs: Vec<&&Field> = all_field_refs
        .iter()
        .filter(|f| {
            !field_is_classified(f)
                && !field_hidden_from_json(f)
                && !field_already_skips_serialization(f)
        })
        .copied()
        .collect();
    // #2148: the console REPL shows the same fields a JSON response carries.
    // A model with classified columns has no `Serialize` impl, so it projects
    // its visible fields through a view struct that keeps their serde
    // attributes (`rename`, `serialize_with`, ...).
    let repl_registration = {
        let names: Vec<String> = serializable_field_refs
            .iter()
            .filter_map(|f| schema_property_name(f, schema_rename_all_rule))
            .collect();
        let projection = if has_classified {
            let view_fields = serializable_field_refs.iter().filter_map(|f| {
                let ident = f.ident.as_ref()?;
                let ty = &f.ty;
                let serde_attrs = f.attrs.iter().filter(|a| a.path().is_ident("serde"));
                Some(quote! { #(#serde_attrs)* #ident: #ty })
            });
            quote! { fields [#(#view_fields),*] }
        } else {
            quote! { serde }
        };
        quote! {
            ::autumn_web::__autumn_register_repl_model!(
                #name,
                ::core::stringify!(#name),
                #table_name,
                [#(#names),*],
                #projection
            );
        }
    };
    // `skip_serializing_if` is the third member of the omission family, after
    // the unconditional `skip` / `skip_serializing` filtered above. It differs
    // in kind: the field DOES appear in some responses, so the property stays —
    // it just cannot be `required`, because a response that trips the predicate
    // omits it and a strict client would reject that response.
    //
    // Sound because this schema describes a RESPONSE only. A request body of
    // the model type uses the request schema below (#2607).
    // `#[derive(OpenApiSchema)]` has one schema for both directions, so it
    // refuses the shape instead: serde still rejects a request that omits the
    // field.
    let query_struct_schema_body = emit_schema_fn_body_full(
        &serializable_field_refs,
        false,
        &[],
        schema_rename_all_rule,
        &|f: &Field| field_has_skip_serializing_if(f),
    );
    // Whether a container `#[serde(...)]` re-shapes what the QUERY struct
    // serializes to, in which case the field-by-field schema above describes a
    // response the server never sends and must not be registered.
    //
    // Direction matters, and only the serialize side does: this schema describes
    // a RESPONSE (the generated API takes `New*` / `Update*` as request bodies).
    // So:
    //   * `transparent`     — writes the inner value, not an object     → skip
    //   * `into = "X"`      — Serialize converts to X and writes X's shape → skip
    //   * `tag = "t"`       — adds a tag field to the output            → skip
    //   * `from` / `try_from` — DESERIALIZE-side only; serialization is
    //                         unaffected, so the response shape is still these
    //                         fields                                    → keep
    //   * split `rename_all` — the read schema already takes the serialize
    //                         side, which is the side a response uses   → keep
    //
    // Declining registration rather than raising a compile error: `#[model]` is
    // a core macro, and refusing to compile an app that legitimately uses
    // `#[serde(into = ...)]` would be a breaking change out of proportion to the
    // problem. Falling back to the opaque placeholder restores the pre-#802
    // behaviour for exactly these models, which is honest rather than wrong —
    // and `autumn openapi export` names every placeholder it emits, so the
    // author is told rather than left guessing.
    //
    // The same question has to be asked of the FIELDS, not just the container:
    // a field-level attribute re-shapes one property where a container one
    // re-shapes the whole object, but either way the emitted schema stops
    // describing the response. Only fields that actually reach the schema are
    // consulted — `serializable_field_refs`, not every field — because an
    // adapter on a field the response never carries cannot misdescribe it.
    //
    //   * `flatten`          — serde merges this field's keys into the parent
    //                          object while the emitter publishes it as a
    //                          nested property                        → skip
    //   * `with = "m"`       — sets both directions; the serialize half can
    //                          write any shape (an `i64` as a string, say),
    //                          so the Rust type no longer describes it → skip
    //   * `serialize_with`   — the serialize half alone, same reason    → skip
    //   * `deserialize_with` — DESERIALIZE-side only; the response is still
    //                          the Rust type                            → keep
    let query_field_reshaped = serializable_field_refs.iter().any(|f| {
        serde_bare_word(&f.attrs, &["flatten"]).is_some()
            || serde_valued_key(&f.attrs, &["with", "serialize_with"]).is_some()
    });
    let query_struct_reshaped = serde_bare_word(outer_attrs, &["transparent"]).is_some()
        || serde_valued_key(outer_attrs, &["into", "tag"]).is_some()
        || query_field_reshaped;
    let query_schema_descriptor = if query_struct_reshaped {
        quote! {}
    } else {
        quote! {
            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::openapi::DerivedSchemaDescriptor {
                    name: stringify!(#name),
                    identity: ::autumn_web::openapi::type_name_of::<#name>,
                    schema: <#name as ::autumn_web::openapi::OpenApiSchema>::schema,
                }
            }
        }
    };

    // #2607: a custom route can take `Json<Model>`. That request includes the
    // fields the read schema skips (`#[private]`, hidden `#[encrypted]`,
    // `#[classified]`), and `skip_serializing_if` does not make a field
    // optional in it. Submit the request schema as an override. The spec
    // builder makes one component when the two schemas are equal.
    //
    // A deserialize-side adapter makes the field types wrong for a request.
    // An `alias` adds a second accepted name. Then the override has no schema,
    // and the request is the placeholder. `#[derive(OpenApiSchema)]` refuses
    // the same attributes.
    let request_field_refs: Vec<&&Field> = all_field_refs
        .iter()
        .filter(|f| serde_bare_word(&f.attrs, &["skip", "skip_deserializing"]).is_none())
        .copied()
        .collect();
    let request_reshaped = serde_bare_word(outer_attrs, &["transparent"]).is_some()
        || serde_valued_key(outer_attrs, &["from", "try_from", "tag"]).is_some()
        || request_field_refs.iter().any(|f| {
            serde_bare_word(&f.attrs, &["flatten"]).is_some()
                || serde_valued_key(&f.attrs, &["with", "deserialize_with", "alias"]).is_some()
        });
    let request_schema_descriptor = if request_reshaped {
        quote! {
            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::openapi::DirectionalSchemaDescriptor {
                    identity: ::autumn_web::openapi::type_name_of::<#name>,
                    direction: ::autumn_web::openapi::SchemaDirection::Request,
                    schema: ::core::option::Option::None,
                }
            }
        }
    } else {
        let request_rename_all_rule =
            serde_rename_all_rule_for(outer_attrs, SerdeSide::Deserialize);
        let container_default = has_serde_default(outer_attrs);
        let request_schema_body = emit_request_schema_fn_body(
            &request_field_refs,
            request_rename_all_rule.as_deref(),
            &|f: &Field| container_default || has_serde_default(&f.attrs),
        );
        // `deny_unknown_fields` rejects every key not in the schema.
        let request_schema_body =
            if serde_bare_word(outer_attrs, &["deny_unknown_fields"]).is_some() {
                quote! {{
                    let mut __autumn_request = { #request_schema_body };
                    if let ::core::option::Option::Some(__autumn_object) =
                        __autumn_request.as_object_mut()
                    {
                        __autumn_object.insert(
                            "additionalProperties".to_owned(),
                            ::autumn_web::reexports::serde_json::json!(false),
                        );
                    }
                    __autumn_request
                }}
            } else {
                request_schema_body
            };
        quote! {
            impl #name {
                #[doc(hidden)]
                pub fn __autumn_openapi_request_schema()
                    -> ::autumn_web::reexports::serde_json::Value
                {
                    #request_schema_body
                }
            }

            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::openapi::DirectionalSchemaDescriptor {
                    identity: ::autumn_web::openapi::type_name_of::<#name>,
                    direction: ::autumn_web::openapi::SchemaDirection::Request,
                    schema: ::core::option::Option::Some(#name::__autumn_openapi_request_schema),
                }
            }
        }
    };

    // #2607: `NewModel` skips a classified field on serialize. Thus a response
    // does not have it, but its one schema requires it. Submit a response
    // schema without those fields. With no classified field, submit nothing.
    let new_response_hidden: Vec<String> = fields_for_new
        .iter()
        .filter(|f| field_is_classified(f))
        .filter_map(|f| f.ident.as_ref().map(unraw_ident))
        .collect();
    let new_response_schema_descriptor = if new_response_hidden.is_empty() {
        quote! {}
    } else {
        quote! {
            impl #new_name {
                #[doc(hidden)]
                pub fn __autumn_openapi_response_schema()
                    -> ::autumn_web::reexports::serde_json::Value
                {
                    let mut __schema =
                        <#new_name as ::autumn_web::openapi::OpenApiSchema>::schema();
                    ::autumn_web::openapi::remove_schema_properties(
                        &mut __schema,
                        &[#(#new_response_hidden),*],
                    );
                    __schema
                }
            }

            ::autumn_web::reexports::inventory::submit! {
                ::autumn_web::openapi::DirectionalSchemaDescriptor {
                    identity: ::autumn_web::openapi::type_name_of::<#new_name>,
                    direction: ::autumn_web::openapi::SchemaDirection::Response,
                    schema: ::core::option::Option::Some(
                        #new_name::__autumn_openapi_response_schema
                    ),
                }
            }
        }
    };

    // `NewModel` carries `#[serde(default)]` on every non-`Option` `bool` (see
    // the `bool_default` wiring in the struct emitter), so a POST body may omit
    // one and get `false`. Requiredness has to follow that, not the Rust type,
    // or a generated client is forced to send a value the server does not need.
    // RAW identifiers, not the model's serde names. The `New*` / `Update*`
    // structs deliberately do not inherit `#[serde(rename_all)]` or a field
    // `#[serde(rename)]` — pinned by `form_for_derive.rs` — so a body is decoded
    // under the bare Rust identifiers. Advertising the model's renamed keys
    // would make every generated POST/PUT fail with a missing-field error.
    let new_struct_schema_body =
        emit_companion_schema_fn_body(CompanionStruct::New, &fields_for_new, &[], &|f: &Field| {
            !is_option_type(&f.ty) && type_name_str(&f.ty) == "bool"
        });
    // A `NewModel` datetime field carries the datetime-local-tolerant
    // deserializer this macro injects itself (`datetime_local_serde_attr`, wired
    // in at the `new_fields` construction above). That adapter accepts BOTH RFC
    // 3339 and the offsetless shape `<input type="datetime-local">` posts, while
    // this schema is built from the original field type and `scalar_json_schema`
    // labels every `DateTime` `format: date-time` — whose RFC 3339 production
    // requires an offset. A strict validator therefore rejects a create body the
    // generated POST handler accepts.
    //
    // Widened to the union rather than split by direction: every value a
    // response emits is RFC 3339, which is inside the union, so one schema stays
    // honest for both sides. That is the same reasoning as the `Patch<T>`
    // nullability widening, and is what distinguishes this from the two
    // direction-blind cases in #2607, where the correct request and response
    // schemas genuinely disagree and no single document can serve both.
    //
    // The predicate is `datetime_local_serde_attr` itself, not a re-derivation of
    // "is this a datetime": the schema must describe exactly the fields that
    // actually receive the adapter, or the two drift.
    //
    // Nullability is carried alongside the name and re-applied below.
    // `datetime_local_serde_attr` accepts `Option<DateTime<..>>` too (it unwraps
    // the `Option` before matching), so this widening reaches optional datetime
    // columns as well — and replacing the property wholesale would DISCARD the
    // `oneOf [.., null]` branch the emitter put there, while the generated
    // deserializer still accepts an explicit `null`. A string-only schema would
    // then reject a valid create payload.
    let datetime_local_properties: Vec<(String, bool)> = fields_for_new
        .iter()
        .filter(|f| datetime_local_serde_attr(&f.ty).is_some())
        .filter_map(|f| {
            // the companion schema above uses raw names, so the property is the bare ident.
            let raw = f.ident.as_ref()?.to_string();
            let name = raw.strip_prefix("r#").unwrap_or(&raw).to_owned();
            Some((name, is_option_type(&f.ty)))
        })
        .collect();
    let datetime_local_property_names: Vec<&String> =
        datetime_local_properties.iter().map(|(n, _)| n).collect();
    let datetime_local_property_nullable: Vec<bool> =
        datetime_local_properties.iter().map(|(_, n)| *n).collect();
    let new_struct_schema_body = if datetime_local_property_names.is_empty() {
        new_struct_schema_body
    } else {
        quote! {{
            let mut __autumn_new_schema = { #new_struct_schema_body };
            if let Some(__autumn_props) = __autumn_new_schema
                .get_mut("properties")
                .and_then(|__p| __p.as_object_mut())
            {
                for (__autumn_name, __autumn_nullable) in [
                    #((#datetime_local_property_names, #datetime_local_property_nullable)),*
                ] {
                    if let Some(__autumn_prop) = __autumn_props.get_mut(__autumn_name) {
                        let __autumn_widened = ::autumn_web::reexports::serde_json::json!({
                            "type": "string",
                            "description": "RFC 3339, or an offsetless local datetime \
                                            (YYYY-MM-DDTHH:MM[:SS[.f]]) as posted by an \
                                            HTML `datetime-local` control.",
                        });
                        // An optional column keeps its null branch: the adapter
                        // unwraps the `Option` but the deserializer still takes
                        // an explicit `null`.
                        *__autumn_prop = if __autumn_nullable {
                            ::autumn_web::reexports::serde_json::json!({
                                "oneOf": [__autumn_widened, { "type": "null" }]
                            })
                        } else {
                            __autumn_widened
                        };
                    }
                }
            }
            __autumn_new_schema
        }}
    };
    // Every mutable field of `UpdateModel` is `Patch<T>`, and `null` has a
    // meaning on both sides of the wire. `Deserialize` maps `null` to
    // `Patch::Clear`. `Serialize` writes `null` for `Clear`. `Unchanged` is
    // absent. A plain, non-nullable `T` schema is wrong in both directions. A
    // validator rejects a valid clear request. It also rejects a response with
    // a cleared field. Widen each field to `oneOf [T, null]`, the same shape
    // as `Option<T>`.
    //
    // The lock-version column passed as `extra` is NOT a `Patch<T>` (see the
    // `update_fields` construction above) and stays required and non-nullable.
    let update_struct_schema_body = {
        let extra: &[&&Field] = lock_version_field.as_slice();
        emit_companion_schema_fn_body(CompanionStruct::Update, &fields_for_new, extra, &|_| false)
    };
    // `Decimal` writes a string but reads a string or a number (#3427). The
    // request schemas name both; the read schema is not touched. The helper
    // acts only on a property equal to the decimal schema, so no type test
    // is needed here.
    let new_struct_schema_body = widen_decimals_tokens(&new_struct_schema_body);
    let update_struct_schema_body = widen_decimals_tokens(&update_struct_schema_body);
    let commit_hook_serialize_fields: Vec<TokenStream> = all_fields
        .iter()
        .map(|f| {
            let ident = named(f);
            let ty = &f.ty;
            let field_name = LitStr::new(&ident.to_string(), ident.span());
            let field_value = if has_hook_serde_adapter(f, SerdeAdapterMode::Serialize) {
                let serde_attrs = hook_serde_adapter_attrs(f, SerdeAdapterMode::Serialize);
                quote! {
                    {
                        #[derive(::serde::Serialize)]
                        struct __AutumnCommitHookSerializeField {
                            #(#serde_attrs)*
                            value: #ty,
                        }
                        let __autumn_field = __AutumnCommitHookSerializeField {
                            value: self.#ident.clone(),
                        };
                        let __autumn_field_value =
                            ::autumn_web::reexports::serde_json::to_value(&__autumn_field)
                                .map_err(|__error| {
                                    ::autumn_web::AutumnError::internal_server_error_msg(format!(
                                        "serialize repository commit hook record field {}.{}: {}",
                                        stringify!(#name),
                                        #field_name,
                                        __error
                                    ))
                                })?;
                        match __autumn_field_value {
                            ::autumn_web::reexports::serde_json::Value::Object(mut __autumn_field_object) => {
                                __autumn_field_object.remove("value").ok_or_else(|| {
                                    ::autumn_web::AutumnError::internal_server_error_msg(format!(
                                        "serialize repository commit hook record field {}.{}: missing adapter output",
                                        stringify!(#name),
                                        #field_name
                                    ))
                                })?
                            }
                            __autumn_other => {
                                return Err(::autumn_web::AutumnError::internal_server_error_msg(format!(
                                    "serialize repository commit hook record field {}.{}: expected adapter object, got {}",
                                    stringify!(#name),
                                    #field_name,
                                    __autumn_other
                                )));
                            }
                        }
                    }
                }
            } else {
                // A `jiff` time column is written in the text `chrono`'s serde
                // wrote for the type it replaced (`.120`, not `.12`), so a
                // ledger head written before the move still compares equal to
                // the unchanged live row, and its hash still covers the same
                // bytes.
                let value = if time_column(ty).is_some() {
                    quote! { ::autumn_web::time::compat::ChronoJson(&self.#ident) }
                } else {
                    quote! { &self.#ident }
                };
                // A secret digest has no `Serialize`. The journal keeps its
                // text, as the table does.
                if super::secret_fields::secret_digest_type_name(ty).is_some() {
                    let text = if option_inner_type(ty).is_some() {
                        quote! {
                            self.#ident.as_ref().map_or(
                                ::autumn_web::reexports::serde_json::Value::Null,
                                |__digest| ::autumn_web::reexports::serde_json::Value::String(
                                    ::std::borrow::ToOwned::to_owned(__digest.expose_secret()),
                                ),
                            )
                        }
                    } else {
                        quote! {
                            ::autumn_web::reexports::serde_json::Value::String(
                                ::std::borrow::ToOwned::to_owned(self.#ident.expose_secret()),
                            )
                        }
                    };
                    return quote! {
                        __autumn_object.insert(::std::string::String::from(#field_name), #text);
                    };
                }
                quote! {
                    ::autumn_web::reexports::serde_json::to_value(#value)
                        .map_err(|__error| {
                            ::autumn_web::AutumnError::internal_server_error_msg(format!(
                                "serialize repository commit hook record field {}.{}: {}",
                                stringify!(#name),
                                #field_name,
                                __error
                            ))
                        })?
                }
            };
            quote! {
                __autumn_object.insert(
                    ::std::string::String::from(#field_name),
                    #field_value
                );
            }
        })
        .collect();
    let commit_hook_deserialize_fields: Vec<TokenStream> = all_fields
        .iter()
        .map(|f| {
            let ident = named(f);
            let ty = &f.ty;
            let field_name = LitStr::new(&ident.to_string(), ident.span());
            let missing_default = commit_hook_missing_field_default_expr(f);
            let field_value = if has_hook_serde_adapter(f, SerdeAdapterMode::Deserialize) {
                let serde_attrs = hook_serde_adapter_attrs(f, SerdeAdapterMode::Deserialize);
                quote! {
                    {
                        #[derive(::serde::Deserialize)]
                        struct __AutumnCommitHookDeserializeField {
                            #(#serde_attrs)*
                            value: #ty,
                        }
                        let mut __autumn_wrapper_object =
                            ::autumn_web::reexports::serde_json::Map::new();
                        __autumn_wrapper_object.insert(
                            ::std::string::String::from("value"),
                            __autumn_field,
                        );
                        let __autumn_wrapper: __AutumnCommitHookDeserializeField =
                            ::autumn_web::reexports::serde_json::from_value(
                                ::autumn_web::reexports::serde_json::Value::Object(
                                    __autumn_wrapper_object,
                                ),
                            )
                            .map_err(|__error| {
                                ::autumn_web::AutumnError::internal_server_error_msg(format!(
                                    "deserialize repository commit hook record field {}.{}: {}",
                                    stringify!(#name),
                                    #field_name,
                                    __error
                                ))
                            })?;
                        __autumn_wrapper.value
                    }
                }
            } else {
                quote! {
                    ::autumn_web::reexports::serde_json::from_value(__autumn_field)
                        .map_err(|__error| {
                            ::autumn_web::AutumnError::internal_server_error_msg(format!(
                                "deserialize repository commit hook record field {}.{}: {}",
                                stringify!(#name),
                                #field_name,
                                __error
                            ))
                        })?
                }
            };
            // #1654: the local binding feeds `Self { #ident: #ident }`, so it has
            // to be the *model's* field type -- the taint wrapper for a
            // classified column, which deserializes transparently. A
            // `#[serde(default = "path")]` fallback returns the *declared* type,
            // so it is classified on the way into the binding.
            let ty = model_field_ty(f);
            let missing_default = if classified_marker_for(f).is_some() {
                missing_default
                    .map(|d| quote! { ::autumn_web::classify::Classified::new(#d) })
            } else {
                missing_default
            };
            missing_default.map_or_else(
                || {
                    quote! {
                    let #ident: #ty = {
                        let __autumn_field = __autumn_object.remove(#field_name)
                            .ok_or_else(|| {
                                ::autumn_web::AutumnError::internal_server_error_msg(format!(
                                    "deserialize repository commit hook record field {}.{}: missing field",
                                    stringify!(#name),
                                    #field_name
                                ))
                            })?;
                        #field_value
                    };
                }
                },
                |missing_default| {
                    quote! {
                    let #ident: #ty = match __autumn_object.remove(#field_name) {
                        ::core::option::Option::Some(__autumn_field) => {
                            #field_value
                        }
                        ::core::option::Option::None => {
                            #missing_default
                        }
                    };
                }
                },
            )
        })
        .collect();
    let ledger_non_finite_checks: Vec<TokenStream> = all_fields
        .iter()
        .map(|f| {
            let ident = named(f);
            let field_name = LitStr::new(&ident.to_string(), ident.span());
            quote! {
                if (&::autumn_web::ledger::NonFiniteProbe(&self.#ident)).autumn_has_non_finite() {
                    return ::core::option::Option::Some(#field_name);
                }
            }
        })
        .collect();
    let commit_hook_construct_fields: Vec<TokenStream> = all_fields
        .iter()
        .map(|f| {
            let ident = named(f);
            quote! { #ident: #ident }
        })
        .collect();
    // #1654: the durable commit-hook and ledger payload is a second copy of the record,
    // assembled by serializing every column into JSON. A classified column has no
    // `Serialize` impl — that is the guarantee — so the payload cannot be built, and
    // building it through a back door would put the value in a `serde_json::Value` that
    // anything could hand to a sink. Gating the durable-payload sink is a follow-up
    // slice; until then the combination fails loudly where it is used, naming the
    // column and the fix. Both callers (`commit_hooks = true`, `ledgered = true`) are
    // opt-in, so an ordinary repository over a classified model is unaffected.
    let commit_hook_serialize_body = if has_classified {
        let cols = classified_column_names.join("`, `");
        let message = format!(
            "`{}` has `#[classified]` column(s) `{cols}`, so it cannot be written into the \
             durable commit-hook payload: that payload is a second, unclassified copy of the \
             record. Gating it is a follow-up slice of issue #1654 -- until then, use \
             non-durable `after_commit` hooks on this model, or drop `#[classified]` from the \
             column. (`versioned = true` and `ledgered = true` take the same snapshot and are \
             rejected earlier, at compile time.)",
            unraw_ident(name),
        );
        quote! {
            let _ = &self;
            return ::core::result::Result::Err(
                ::autumn_web::AutumnError::internal_server_error_msg(#message),
            );
        }
    } else {
        quote! {
            let mut __autumn_object = ::autumn_web::reexports::serde_json::Map::new();
            #(#commit_hook_serialize_fields)*
            let mut __autumn_value =
                ::autumn_web::reexports::serde_json::Value::Object(__autumn_object);
            // Encrypted columns must not be persisted in plaintext into the
            // durable `autumn_repository_commit_hooks` table (#805). Rewrite
            // them as recoverable ciphertext in their declared mode.
            #commit_hook_encrypt_stmt
            ::core::result::Result::Ok(__autumn_value)
        }
    };

    let commit_hook_serialize_bounds: Vec<TokenStream> = all_fields
        .iter()
        .filter(|f| !has_hook_serde_adapter(f, SerdeAdapterMode::Serialize))
        .filter(|f| super::secret_fields::secret_digest_type_name(&f.ty).is_none())
        .map(|f| {
            let ty = &f.ty;
            quote! { #ty: ::serde::Serialize }
        })
        .collect();
    let mut commit_hook_deserialize_bounds: Vec<TokenStream> = all_fields
        .iter()
        .filter(|f| !has_hook_serde_adapter(f, SerdeAdapterMode::Deserialize))
        .map(|f| {
            let ty = &f.ty;
            quote! { #ty: ::serde::de::DeserializeOwned }
        })
        .collect();
    commit_hook_deserialize_bounds.extend(
        all_fields
            .iter()
            .filter(|f| !is_option_type(&f.ty))
            .filter(|f| matches!(serde_default_kind(f), Some(SerdeDefaultKind::Default)))
            .map(|f| {
                let ty = &f.ty;
                quote! { #ty: ::core::default::Default }
            }),
    );
    let commit_hook_serialize_where = if commit_hook_serialize_bounds.is_empty() {
        quote! {}
    } else {
        quote! { where #(#commit_hook_serialize_bounds,)* }
    };
    let commit_hook_deserialize_where = if commit_hook_deserialize_bounds.is_empty() {
        quote! {}
    } else {
        quote! { where #(#commit_hook_deserialize_bounds,)* }
    };

    // `impl FormModel for #name` (issue #1135) -- one descriptor per editable
    // column, driving the single-call `form_for::<#name>(...)` builder. The
    // struct-level `rename_all` serialization rule (attrs pass through to the
    // emitted query struct's `Serialize` derive) feeds the descriptors'
    // pre-fill lookup keys for serde-renamed columns.
    let form_model_impl = emit_form_model_impl(
        name,
        &fields_for_new,
        serde_rename_all_serialize_rule(outer_attrs).as_deref(),
    );

    // #1379: normalization codegen.
    //
    // `impl Normalize` canonicalizes each `#[normalize]` column in place; it is
    // generated for the `New*` insert struct (write path) and the model itself.
    // `impl NormalizedModel` powers derived-finder argument normalization and is
    // generated for *every* model (empty match when no columns normalize) so the
    // generic finder call compiles uniformly. Draft (update) normalization is
    // woven into `from_patch` via `normalize_draft_stmts`.
    let names_for_new: std::collections::HashSet<String> = fields_for_new
        .iter()
        .filter_map(|f| f.ident.as_ref().map(std::string::ToString::to_string))
        .collect();
    let normalize_new_stmts: Vec<TokenStream> = normalized_columns
        .iter()
        .filter(|(ident, _, _)| names_for_new.contains(&ident.to_string()))
        .map(|(ident, _, ops)| {
            let expr = emit_normalize_expr(ops, &quote! { ::core::mem::take(&mut self.#ident) });
            quote! { self.#ident = #expr; }
        })
        .collect();
    let normalize_model_stmts: Vec<TokenStream> = normalized_columns
        .iter()
        .map(|(ident, _, ops)| {
            let expr = emit_normalize_expr(ops, &quote! { ::core::mem::take(&mut self.#ident) });
            quote! { self.#ident = #expr; }
        })
        .collect();
    let normalize_draft_stmts: Vec<TokenStream> = normalized_columns
        .iter()
        .map(|(ident, _, ops)| {
            let expr = emit_normalize_expr(ops, &quote! { ::core::mem::take(&mut after.#ident) });
            quote! { after.#ident = #expr; }
        })
        .collect();
    let normalize_lookup_arms: Vec<TokenStream> = normalized_columns
        .iter()
        .map(|(_, lookup_key, ops)| {
            let expr = emit_normalize_expr(ops, &quote! { value.to_owned() });
            quote! { #lookup_key => ::core::option::Option::Some(#expr), }
        })
        .collect();
    // #2692: emit `impl Normalize` for every `New*`, so a `T: Normalize`
    // bound accepts it. If the `New*` has no `#[normalize]` columns, the impl
    // does nothing. Then also emit `NormalizeNoop`, so the repository probe
    // skips the clone (#2634). The read-model impl and `NormalizedModel` are
    // unconditional.
    let normalize_new_noop = if normalize_new_stmts.is_empty() {
        quote! { impl ::autumn_web::normalize::NormalizeNoop for #new_name {} }
    } else {
        quote! {}
    };
    let normalize_new_impl = quote! {
        impl ::autumn_web::normalize::Normalize for #new_name {
            fn normalize(&mut self) {
                #(#normalize_new_stmts)*
            }
        }
        #normalize_new_noop
    };
    let normalize_impls = quote! {
        #normalize_new_impl
        impl ::autumn_web::normalize::Normalize for #name {
            fn normalize(&mut self) {
                #(#normalize_model_stmts)*
            }
        }
        impl ::autumn_web::normalize::NormalizedModel for #name {
            fn normalize_lookup(
                column: &str,
                value: &str,
            ) -> ::core::option::Option<::std::string::String> {
                match column {
                    #(#normalize_lookup_arms)*
                    _ => ::core::option::Option::None,
                }
            }
        }
    };

    // ── #1126: allowlisted sort/filter helpers ──────────────────────────
    //
    // `#[repository]` is applied to a *trait* and cannot see the model's
    // columns, so the typed, injection-safe ordering/filtering DSL lives here
    // (the `#[model]` macro knows every field + type) and is called from the
    // generated `list()` method. The allowlist is the set of the model's own
    // scalar columns; an unknown `sort`/`filter` key hits the default match arm
    // and is silently ignored — it can never be interpolated into SQL.
    let list_boxed_ty = quote! {
        ::autumn_web::reexports::diesel::helper_types::IntoBoxed<
            '__lq,
            #table_ident::table,
            ::autumn_web::RuntimeBackend,
        >
    };
    // Single primary key used for the default order + tie-break. Absent for
    // composite/id-less models, in which case ordering is best-effort.
    let list_pk: Option<&syn::Ident> = if id_field_names.len() == 1 {
        Some(id_field_names[0])
    } else {
        None
    };
    let mut list_sort_arms: Vec<TokenStream> = Vec::new();
    let mut list_filter_arms: Vec<TokenStream> = Vec::new();
    for field in &all_fields {
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        // #1654: `?filter[col]=` and `?sort=col` are client-controlled, so a
        // classified column in either allowlist is a leak that compiles: the
        // filter is an unauthenticated equality oracle over the personal data,
        // and the sort orders the whole result set by it. Neither goes through a
        // declassification boundary, so neither can appear in the manifest.
        // Look it up by name explicitly rather than by trusting the DB column,
        // then leave it out of both allowlists.
        if classified_columns.iter().any(|(cid, ..)| *cid == ident) {
            continue;
        }
        // #1771: the same reasoning for a confidential column and its
        // blind-index companion. Neither is orderable or filterable today (the
        // type lists below hold no `Sealed` or `BlindIndex`), but the exclusion
        // is explicit so a later edit to those lists cannot open a client-driven
        // equality oracle over a sealed value.
        let name = unraw_ident(ident);
        if confidential_columns
            .iter()
            .any(|(col, bidx)| *col == name || bidx.as_deref() == Some(name.as_str()))
        {
            continue;
        }
        // A column hidden from JSON (`#[private]`, a hidden `#[encrypted]`
        // column, or the author's own `#[serde(skip)]` / `skip_serializing`) is
        // not filterable or sortable either. Else `?filter[col]=` is an equality
        // oracle. `?sort=col` is worse: a visitor who can write that column in a
        // row of their own reads the others from where that row lands.
        if field_hidden_from_json(field) || field_already_skips_serialization(field) {
            continue;
        }
        let raw = ident.to_string();
        let col = raw.strip_prefix("r#").unwrap_or(&raw).to_string();
        // The table column: `#[diesel(column_name)]` when renamed (#3033).
        let col_ident = column_ident(&physical_column(field));
        let is_option = option_inner_type(&field.ty).is_some();
        let base_ty = option_inner_type(&field.ty).unwrap_or(&field.ty);
        let Some(last) = ty_last_ident(base_ty) else {
            continue;
        };
        // Sortable: any scalar column that maps to an orderable SQL type
        // (nullable columns included — ordering nulls is well-defined).
        let orderable = matches!(
            last.as_str(),
            "String"
                | "i16"
                | "i32"
                | "i64"
                | "bool"
                | "f32"
                | "f64"
                | "Decimal"
                | "Uuid"
                // `SqliteUuid` (issue #1924) is hyphenated lowercase text, which
                // sorts in UUID byte order. `SqliteDecimal` is deliberately
                // absent: its column is TEXT, so SQL would order it
                // lexicographically ("9" after "10") and the header would lie.
                | "SqliteUuid"
                | "Timestamp"
                | "Date"
                | "Time"
                | "NaiveDateTime"
                | "NaiveDate"
                | "NaiveTime"
                | "DateTime"
        );
        if orderable {
            let is_pk = list_pk.is_some_and(|pk| pk == ident);
            let tie_break = match (is_pk, list_pk) {
                // No redundant `ORDER BY id, id`, and no tie-break when the
                // model has no single primary key.
                (true, _) | (_, None) => quote! {},
                (false, Some(_)) => {
                    quote! { .then_order_by(#table_ident::#pk_column_ident.desc()) }
                }
            };
            list_sort_arms.push(quote! {
                ::core::option::Option::Some(#col) => match __dir {
                    ::autumn_web::pagination::SortDir::Asc =>
                        __q.order(#table_ident::#col_ident.asc()) #tie_break,
                    ::autumn_web::pagination::SortDir::Desc =>
                        __q.order(#table_ident::#col_ident.desc()) #tie_break,
                },
            });
        }
        // Filterable (equality only): non-null String / integer / bool. Other
        // types are excluded — see the `list()` doc comment.
        if !is_option {
            match last.as_str() {
                "String" => list_filter_arms.push(quote! {
                    #col => { __q = __q.filter(#table_ident::#col_ident.eq(__val.to_owned())); }
                }),
                "i16" | "i32" | "i64" | "bool" => {
                    let parse_ty = format_ident!("{last}");
                    list_filter_arms.push(quote! {
                        #col => {
                            if let ::core::result::Result::Ok(__v) = __val.parse::<#parse_ty>() {
                                __q = __q.filter(#table_ident::#col_ident.eq(__v));
                            }
                        }
                    });
                }
                _ => {}
            }
        }
    }
    let list_default_order = list_pk.map_or_else(
        || quote! { __q },
        |_| quote! { __q.order(#table_ident::#pk_column_ident.desc()) },
    );
    let list_filter_body = if list_filter_arms.is_empty() {
        quote! { let _ = &__query; __q }
    } else {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            for (__col, __val) in __query.filters() {
                match __col {
                    #(#list_filter_arms)*
                    _ => {}
                }
            }
            __q
        }
    };
    let list_order_body = if list_sort_arms.is_empty() {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            let _ = __query;
            #list_default_order
        }
    } else {
        quote! {
            use ::autumn_web::reexports::diesel::prelude::*;
            let __dir = __query.direction();
            match __query.sort() {
                #(#list_sort_arms)*
                _ => #list_default_order,
            }
        }
    };
    let list_query_helpers = quote! {
        impl #name {
            /// Apply the allowlisted equality filters carried by a
            /// [`::autumn_web::pagination::ListQuery`] to a boxed query.
            ///
            /// Generated by `#[model]` for the repository `list()` method; not
            /// part of the public API. Only the model's own non-null
            /// `String`/integer/`bool` columns are filterable, and only when
            /// JSON shows them — any other requested `filter[..]` key is
            /// ignored.
            #[doc(hidden)]
            #[allow(unused_mut, clippy::allow_attributes)]
            pub fn __autumn_list_apply_filters<'__lq>(
                mut __q: #list_boxed_ty,
                __query: &::autumn_web::pagination::ListQuery,
            ) -> #list_boxed_ty {
                #list_filter_body
            }

            /// Apply the allowlisted ordering carried by a
            /// [`::autumn_web::pagination::ListQuery`] to a boxed query,
            /// defaulting to primary-key-descending when the requested `sort`
            /// key is empty or names a non-orderable column.
            ///
            /// Generated by `#[model]`; not part of the public API.
            #[doc(hidden)]
            #[allow(clippy::allow_attributes)]
            pub fn __autumn_list_apply_order<'__lq>(
                __q: #list_boxed_ty,
                __query: &::autumn_web::pagination::ListQuery,
            ) -> #list_boxed_ty {
                #list_order_body
            }
        }
    };

    quote! {
        #encrypted_use

        #(#classified_items)*

        #list_query_helpers

        #[derive(#name_debug_derive Clone, ::diesel::Queryable, ::diesel::Selectable, ::diesel::AsChangeset, ::diesel::Insertable)]
        #query_serde_derive
        // #1778: derive `validator::Validate` on the read model (gated on
        // `has_validation`, symmetric with New*/Update*) so the merged model
        // built by `from_patch` can be validated on the update path. See the
        // `query_fields` comment for why concrete `T` fields dodge the E0119
        // walls that block the same validators on `Patch<T>`.
        #validate_derive
        #[diesel(table_name = #table_ident)]
        #(#filtered_outer_attrs)*
        #vis struct #name {
            #(#query_fields,)*
        }
        #name_debug_impl

        #form_model_impl

        #normalize_impls

        #[derive(#new_debug_derive Clone, ::diesel::Insertable)]
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        #validate_derive
        #[diesel(table_name = #table_ident)]
        // diesel's default, `true`, makes every column defaultable, and diesel
        // never caches such an INSERT: each run prepares it again, which is one
        // more round trip. Only an `Option` column needs it, and sets it itself.
        #[diesel(treat_none_as_default_value = false)]
        #vis struct #new_name {
            #(#new_fields,)*
        }
        #new_debug_impl

        #[derive(#update_debug_derive Clone, Default)]
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        #validate_derive
        #vis struct #update_name {
            #(#update_fields,)*
        }
        #update_debug_impl

        /// Diesel-compatible changeset derived from `Patch<T>` fields.
        ///
        /// This type bridges the `Patch`-based `UpdateX` and Diesel's
        /// `AsChangeset` trait. Use `UpdateX::__to_changeset()` to convert.
        #[doc(hidden)]
        #[derive(#changeset_debug_derive Clone, ::diesel::AsChangeset)]
        #[diesel(table_name = #table_ident)]
        pub struct #changeset_name {
            #(#changeset_fields,)*
        }
        #changeset_debug_impl

        impl #name {
            /// Column names on this model that are at-rest encrypted.
            ///
            /// Emitted for every model (empty when none are encrypted) so that
            /// version history, log scrubbing, and the admin plugin can redact
            /// encrypted columns by default. See `autumn_web::encryption`.
            #[doc(hidden)]
            pub const __AUTUMN_ENCRYPTED_COLUMNS: &'static [&'static str] =
                &[#(#encrypted_column_names),*];

            /// Column names on this model marked `#[classified]` (#1654).
            ///
            /// Emitted for every model (empty when none are classified). The
            /// compile-time guarantee is carried by the columns' types, not by
            /// this list -- it exists so a surface without a compile-time view
            /// of the model (the admin plugin, an operator report) can ask which
            /// columns hold personal data, and so the `Json` sink diagnostic can
            /// point somewhere when it can only name the model.
            #[doc(hidden)]
            pub const __AUTUMN_CLASSIFIED_COLUMNS: &'static [&'static str] =
                &[#(#classified_column_names),*];

            /// Column names on this model marked `#[confidential]` (#1771).
            ///
            /// Emitted for every model (empty when none are confidential). The
            /// `#[repository]` macro reads this list at build time to refuse a
            /// server-side predicate over a sealed column, and surfaces without
            /// a compile-time view of the model read it to redact.
            #[doc(hidden)]
            pub const __AUTUMN_CONFIDENTIAL_COLUMNS: &'static [&'static str] =
                &[#(#confidential_column_names),*];

            /// Column names on this model declared `#[translatable]` (#1384).
            ///
            /// Emitted for every model (empty when none are translatable) so
            /// that surfaces without a compile-time view of the model can ask
            /// which columns hold a per-locale container.
            #[doc(hidden)]
            pub const __AUTUMN_TRANSLATABLE_COLUMNS: &'static [&'static str] =
                &[#(#translatable_column_names),*];

            /// Column names on this model declared `#[collaborative]` (#1806).
            ///
            /// Emitted for every model (empty when none are collaborative) so
            /// that surfaces without a compile-time view of the model can ask
            /// which columns hold a CRDT document.
            #[doc(hidden)]
            pub const __AUTUMN_COLLABORATIVE_COLUMNS: &'static [&'static str] =
                &[#(#collaborative_column_names),*];
        }

        #(#encrypted_inventory)*
        #(#confidential_type_assertions)*
        #(#confidential_inventory)*

        #translatable_items
        #(#translatable_inventory)*

        #column_consts

        #collaborative_items
        #(#collaborative_inventory)*

        impl #update_name {
            #[doc(hidden)]
            #[must_use]
            pub fn __to_changeset(&self) -> #changeset_name {
                #changeset_name {
                    #(#changeset_conversions,)*
                }
            }
        }

        impl #name {
            pub const __AUTUMN_COLUMN_COUNT: usize = #column_count;

            #[doc(hidden)]
            pub fn __autumn_column_count(&self) -> usize {
                Self::__AUTUMN_COLUMN_COUNT
            }

            #[doc(hidden)]
            pub fn __autumn_upsert_set() -> impl ::autumn_web::reexports::diesel::query_builder::AsChangeset<
                Target = #table_ident::table,
                Changeset = impl ::autumn_web::reexports::diesel::query_builder::QueryFragment<::autumn_web::RuntimeBackend> + ::core::marker::Send + ::core::marker::Sync + 'static
            > + ::core::marker::Send + ::core::marker::Sync + 'static {
                use ::autumn_web::reexports::diesel::ExpressionMethods as _;
                (#(#upsert_columns,)*)
            }

            #[doc(hidden)]
            pub async fn __autumn_execute_upsert(
                chunk: &[Self],
                tenant_id: ::core::option::Option<&str>,
                conn: &mut ::autumn_web::RuntimeConnection,
            ) -> ::core::result::Result<::std::vec::Vec<Self>, ::autumn_web::reexports::diesel::result::Error> {
                use ::autumn_web::reexports::diesel::prelude::*;
                use ::autumn_web::reexports::diesel_async::RunQueryDsl;

                // Postgres builds one batched `INSERT … ON CONFLICT … DO UPDATE …
                // RETURNING` over the whole chunk. SQLite cannot express a multi-row
                // `VALUES` with the `DEFAULT` keyword — `BatchInsert<…, false>` has no
                // `QueryFragment<Sqlite>` — so it upserts row by row, each `INSERT …
                // ON CONFLICT(id) DO UPDATE … WHERE … RETURNING`, valid single-row on
                // SQLite with the `returning_clauses` flag. The caller
                // (`save_many`/`upsert_many`) already runs this inside a transaction,
                // so the per-row loop stays atomic. The per-row body
                // (`#execute_upsert_body_sqlite`) applies the same tenant and
                // lock-version `DO UPDATE … WHERE` refinements as the Postgres arm —
                // `diesel::upsert::excluded` is the backend-agnostic form — so
                // cross-tenant ids are left untouched, with no cross-tenant row
                // movement, and stale lock-version rows drop out of RETURNING, matching
                // Postgres exactly (#1996, PR #2021).
                ::autumn_web::backend_select! {
                    pg => {
                        let stmt = ::autumn_web::reexports::diesel::insert_into(#table_ident::table)
                            // Owned `Vec` (not `&[Self]`): encrypted columns use diesel
                            // `serialize_as`, which only implements `Insertable` for owned
                            // values. `to_vec()` also works for plain models.
                            .values(chunk.to_vec())
                            .on_conflict(#table_ident::#pk_column_ident)
                            .do_update()
                            .set(Self::__autumn_upsert_set())
                            // #2854: explicit column list — never rely on physical
                            // column order when decoding the RETURNING rows.
                            .returning(Self::as_select());

                        #execute_upsert_body
                    },
                    sqlite => {
                        let mut __autumn_upserted = ::std::vec::Vec::new();
                        for __autumn_row in chunk.to_vec() {
                            #execute_upsert_body_sqlite
                        }
                        ::core::result::Result::Ok(__autumn_upserted)
                    },
                }
            }



            #[doc(hidden)]
            pub fn __autumn_correlate_new(
                inputs: &[#new_name],
                record: &Self,
                matched: &mut [bool],
            ) -> ::core::option::Option<usize> {
                for (i, input) in inputs.iter().enumerate() {
                    if !matched[i] {
                        if #compare_expr {
                            return ::core::option::Option::Some(i);
                        }
                    }
                }
                ::core::option::Option::None
            }

            #[doc(hidden)]
            pub fn __autumn_correlate_model(
                inputs: &[Self],
                record: &Self,
                matched: &mut [bool],
                ) -> ::core::option::Option<usize> {
                for (i, input) in inputs.iter().enumerate() {
                    if !matched[i] {
                        if #compare_expr {
                            return ::core::option::Option::Some(i);
                        }
                    }
                }
                ::core::option::Option::None
            }
        }

        impl ::autumn_web::repository::AutumnUpsertSetExt for #name {
            type UpsertSet = ::autumn_web::reexports::diesel::dsl::Eq<
                #table_ident::#pk_column_ident,
                #table_ident::#pk_column_ident,
            >;
            fn __autumn_upsert_set() -> Self::UpsertSet {
                use ::autumn_web::reexports::diesel::ExpressionMethods as _;
                #table_ident::#pk_column_ident.eq(#table_ident::#pk_column_ident)
            }
        }

        impl ::autumn_web::repository::AutumnUpsertExecutionExt for #name {
            type Model = Self;
            async fn __autumn_execute_upsert(
                chunk: &[Self::Model],
                tenant_id: ::core::option::Option<&str>,
                conn: &mut ::autumn_web::RuntimeConnection,
            ) -> ::core::result::Result<::std::vec::Vec<Self::Model>, ::autumn_web::reexports::diesel::result::Error> {
                Self::__autumn_execute_upsert(chunk, tenant_id, conn).await
            }
        }

        impl ::autumn_web::repository::AutumnCorrelateExt for #name {
            type NewModel = #new_name;
            fn __autumn_correlate_new(
                inputs: &[Self::NewModel],
                record: &Self,
                matched: &mut [bool],
            ) -> ::core::option::Option<usize> {
                Self::__autumn_correlate_new(inputs, record, matched)
            }

            fn __autumn_correlate_model(
                inputs: &[Self],
                record: &Self,
                matched: &mut [bool],
            ) -> ::core::option::Option<usize> {
                Self::__autumn_correlate_model(inputs, record, matched)
            }
        }


        impl #new_name {
            pub const __AUTUMN_COLUMN_COUNT: usize = #new_column_count;

            #[doc(hidden)]
            pub fn __autumn_column_count(&self) -> usize {
                Self::__AUTUMN_COLUMN_COUNT
            }
        }

        #can_set_tenant_id_impl
        #model_tenant_id_meta_impl
        #model_primary_key_impl

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #vis enum #field_enum_name {
            #(#field_enum_variants,)*
        }

        /// Extension trait providing `from_patch` and per-field `DraftField` accessors
        /// for `UpdateDraft<#name>`.
        ///
        /// Generated by `#[model]`. Import this trait to call `from_patch()` or
        /// field accessor methods on `UpdateDraft<#name>`.
        #vis trait #draft_ext_name {
            /// Build a draft by merging the current record with a patch.
            ///
            /// Returns `Err` if a non-nullable field has `Patch::Clear`.
            fn from_patch(current: &#name, patch: &#update_name) -> ::autumn_web::AutumnResult<::autumn_web::hooks::UpdateDraft<#name>>;

            #(#draft_accessor_sigs)*
        }

        impl #draft_ext_name for ::autumn_web::hooks::UpdateDraft<#name> {
            fn from_patch(current: &#name, patch: &#update_name) -> ::autumn_web::AutumnResult<Self> {
                let mut after = current.clone();
                #(#merge_arms)*
                // #1379: normalize `#[normalize]` columns on the update path
                // (before validation / persistence), so the DB observes the
                // canonical value. No-op when no columns normalize.
                #(#normalize_draft_stmts)*
                // #1778: validate the effective merged model (existing row ∪
                // patch, post-normalization) so the full `#[validate(...)]` set
                // runs against concrete values. No-op when the model declares no
                // validation.
                #merged_validate_stmt
                Ok(Self::new_with_changes(current.clone(), after))
            }

            #(#draft_accessors)*
        }

        /// Factory builder for [`#name`].
        ///
        /// Produced by [`#name::factory()`]. All fields are pre-filled with
        /// `Default::default()` so callers only need to specify the fields that
        /// matter for their scenario.
        #[derive(#factory_debug_derive Clone)]
        #vis struct #factory_name {
            #(#factory_struct_fields,)*
            /// Names of fields the caller explicitly set via a setter. `.fake()`
            /// skips these so explicit overrides always win. (#1343)
            #[doc(hidden)]
            pub __autumn_set: ::std::collections::HashSet<&'static str>,
            /// Whether `.fake()` was requested. When true, unset fields are
            /// filled with generated data at `build()`/`create()` time. (#1343)
            #[doc(hidden)]
            pub __autumn_fake: bool,
        }

        #factory_debug_impl

        impl ::core::default::Default for #factory_name {
            fn default() -> Self {
                Self {
                    #(#factory_default_fields,)*
                    __autumn_set: ::std::collections::HashSet::new(),
                    __autumn_fake: false,
                }
            }
        }

        impl #factory_name {
            #(#factory_setters)*

            /// Fill every field that was not explicitly set with realistic
            /// fake data when building. The value is inferred from each field's
            /// name and type (see `autumn_web::fake`).
            ///
            /// This only flips a flag — values are drawn at `build()`/`create()`
            /// time, so each build produces fresh, varied rows. Set
            /// `AUTUMN_FAKE_SEED` (or call `autumn_web::fake::reseed`) for
            /// reproducible output.
            #[must_use]
            pub fn fake(mut self) -> Self {
                self.__autumn_fake = true;
                self
            }

            /// Alias for [`fake`](Self::fake): fill every field that was not
            /// explicitly set with realistic fake data when building. Provided
            /// so both spellings from the `.fake()`/`.fake_all()` API read
            /// naturally (#1343 AC2).
            #[must_use]
            pub fn fake_all(self) -> Self {
                self.fake()
            }

            /// Build a [`#new_name`] instance from the current factory state.
            ///
            /// Does not touch the database. Use [`#factory_name::create`] to
            /// also persist the record.
            #[must_use]
            pub fn build(self) -> #new_name {
                #(#factory_value_bindings)*
                #(#build_assoc_bindings)*
                #new_name {
                    #(#new_construct_fields,)*
                }
            }

            /// Build `count` [`#new_name`] instances. With `.fake()` each row is
            /// re-drawn, so text fields vary across the batch. Without `.fake()`
            /// the rows are identical copies of the factory state.
            #[must_use]
            pub fn build_many(self, count: usize) -> ::std::vec::Vec<#new_name> {
                let mut out = ::std::vec::Vec::with_capacity(count);
                for _ in 0..count {
                    out.push(::core::clone::Clone::clone(&self).build());
                }
                out
            }

            #factory_create_method

            #factory_create_many_method
        }

        impl #name {
            /// Create a factory builder for constructing [`#name`] instances.
            ///
            /// Returns a [`#factory_name`] with all fields at their [`Default`]
            /// value. Override any subset with the fluent setter methods, then call
            /// `build()` for an in-memory instance or `create(pool)` to persist it.
            #[must_use]
            pub fn factory() -> #factory_name {
                #factory_name::default()
            }

            /// Returns the primary-key value of this model.
            ///
            /// Used by generated `#[factory_assoc]` code to extract the PK from a
            /// pre-built associated instance without hardcoding the field name.
            #[doc(hidden)]
            #[inline]
            pub fn __autumn_pk(&self) -> #pk_ty {
                self.#pk_id.clone()
            }
        }

        // ── #1343 AC4: fake-seeder registration ─────────────────────────
        // Register this model's factory so `autumn seed --count N --model M`
        // (and any seed binary) can generate faked rows by name, without the
        // user editing `src/bin/seed.rs`. The forwarding macro expands to an
        // `inventory::submit!` only when autumn-web is built with the `seed`
        // feature (which implies `db`, and hence `create_many`); otherwise it
        // expands to nothing, so models compile unchanged when seeding is off.
        ::autumn_web::__autumn_register_fake_seeder!(#name, stringify!(#name));

        // ── #2148: console REPL registration ───────────────────────────
        // Expands to nothing unless autumn-web has the `repl` feature.
        #repl_registration

        // ── Architecture-graph node (#1747) ────────────────────────────
        // The model's own declaration of the table it maps to: the join key
        // every route, job and repository edge resolves against.
        ::autumn_web::reexports::inventory::submit! {
            ::autumn_web::graph::ModelGraphDescriptor {
                model: ::core::stringify!(#name),
                model_path: ::core::concat!(
                    ::core::module_path!(),
                    "::",
                    ::core::stringify!(#name)
                ),
                table: #table_name,
                relations: #graph_relations,
                module_path: ::core::module_path!(),
                crate_version: #graph_crate_version,
                file: ::core::file!(),
                line: ::core::line!(),
            }
        }

        // ── Durable commit-hook codec ───────────────────────────────────
        // Hidden durable commit-hook codec. These methods serialize fields
        // individually so public serde visibility attributes do not drop
        // payload data needed by after_*_commit runners.
        impl #name {
            #[doc(hidden)]
            pub fn __autumn_commit_hook_to_value(
                &self,
            ) -> ::autumn_web::AutumnResult<::autumn_web::reexports::serde_json::Value>
            #commit_hook_serialize_where
            {
                #commit_hook_serialize_body
            }

            /// First column holding a `NaN` or infinite float (#2326).
            ///
            /// A snapshot cannot store one: JSON would write `null`.
            #[doc(hidden)]
            #[allow(
                clippy::needless_borrow,
                reason = "the extra borrow selects the fallback impl"
            )]
            pub fn __autumn_ledger_non_finite_column(
                &self,
            ) -> ::core::option::Option<&'static str> {
                #[allow(unused_imports)]
                use ::autumn_web::ledger::{NonFiniteFallback as _, NonFiniteViaFloat as _};
                #(#ledger_non_finite_checks)*
                ::core::option::Option::None
            }

            #[doc(hidden)]
            pub fn __autumn_commit_hook_from_value(
                __autumn_value: ::autumn_web::reexports::serde_json::Value,
            ) -> ::autumn_web::AutumnResult<Self>
            #commit_hook_deserialize_where
            {
                // Encrypted columns are persisted as ciphertext (see
                // `__autumn_commit_hook_to_value`); recover plaintext before the
                // model is reconstructed so replayed hooks see real values.
                let mut __autumn_decoded_value = __autumn_value;
                #commit_hook_decrypt_stmt
                let mut __autumn_object = match __autumn_decoded_value {
                    ::autumn_web::reexports::serde_json::Value::Object(__autumn_object) => __autumn_object,
                    __autumn_other => {
                        return Err(::autumn_web::AutumnError::internal_server_error_msg(format!(
                            "deserialize repository commit hook record for {}: expected object, got {}",
                            stringify!(#name),
                            __autumn_other
                        )));
                    }
                };
                #(#commit_hook_deserialize_fields)*
                Ok(Self {
                    #(#commit_hook_construct_fields,)*
                })
            }
        }

        // ── Optimistic-lock helpers ─────────────────────────────────────
        // Always emitted so the generated repository code can call them
        // unconditionally regardless of whether the model has a
        // `#[lock_version]` field. The `None` paths compile away with zero
        // overhead for models that don't use optimistic locking.
        impl #name {
            /// Returns the current stored lock version, or `None` if this model
            /// does not have a `#[lock_version]` field.
            #[doc(hidden)]
            #[inline]
            pub fn __autumn_lock_version_actual(&self) -> ::core::option::Option<i64> {
                #lock_version_actual_body
            }

            #etag_method
        }

        impl #update_name {
            /// Returns the client-supplied expected lock version, or `None`
            /// if this model does not have a `#[lock_version]` field.
            ///
            /// The repository compares this against the stored version and
            /// returns `RepositoryError::Conflict` on a mismatch.
            #[doc(hidden)]
            #[inline]
            pub fn __autumn_lock_version_expected(&self) -> ::core::option::Option<i64> {
                #lock_version_expected_body
            }
        }

        // ── OpenAPI schema impls ────────────────────────────────────────
        // Always emitted (OpenApiSchema is not feature-gated) so external
        // crates can register rich schemas without the openapi feature.

        impl ::autumn_web::openapi::OpenApiSchema for #name {
            fn schema_name() -> &'static str { stringify!(#name) }
            fn schema() -> ::serde_json::Value {
                #query_struct_schema_body
            }
        }

        impl ::autumn_web::openapi::OpenApiSchema for #new_name {
            fn schema_name() -> &'static str { stringify!(#new_name) }
            fn schema() -> ::serde_json::Value {
                #new_struct_schema_body
            }
        }

        impl ::autumn_web::openapi::OpenApiSchema for #update_name {
            fn schema_name() -> &'static str { stringify!(#update_name) }
            fn schema() -> ::serde_json::Value {
                #update_struct_schema_body
            }
        }

        // Advertise all three schemas by identity in the compile-time inventory
        // the OpenAPI/MCP back-fill consults (issue #802). Without this the
        // `impl`s above exist but nothing can FIND them: the back-fill resolves
        // a referenced type through `DerivedSchemaDescriptor`, so a
        // `#[repository(api = "..")]` endpoint's own model exported as the
        // generic `{"type":"object","title":"X"}` placeholder — an untyped blob
        // in every generated client — even though the real schema was compiled
        // in all along.
        #query_schema_descriptor
        #request_schema_descriptor
        #new_response_schema_descriptor

        ::autumn_web::reexports::inventory::submit! {
            ::autumn_web::openapi::DerivedSchemaDescriptor {
                name: stringify!(#new_name),
                identity: ::autumn_web::openapi::type_name_of::<#new_name>,
                schema: <#new_name as ::autumn_web::openapi::OpenApiSchema>::schema,
            }
        }

        ::autumn_web::reexports::inventory::submit! {
            ::autumn_web::openapi::DerivedSchemaDescriptor {
                name: stringify!(#update_name),
                identity: ::autumn_web::openapi::type_name_of::<#update_name>,
                schema: <#update_name as ::autumn_web::openapi::OpenApiSchema>::schema,
            }
        }

        impl ::autumn_web::repository::AutumnSearchableModel for #name {
            const IS_SEARCHABLE: bool = #is_searchable;
            const SEARCH_LANGUAGE: &'static str = #search_language;
            const SEARCH_FIELDS: &'static [(&'static str, char)] = &[
                #((#search_field_names, #search_field_weights)),*
            ];
        }

        // ── Pluggable search index definition + document (#1191) ────────────
        #search_indexed_impl

        // ── State machine impls (one per #[state_machine] field) ────────────
        #(#state_machine_impls)*

        // ── Associations + eager loading (belongs_to / has_many / has_one) ──
        #preload_retain_impl
        #association_items

        // ── Model-declared dependent cascade specs (#1738) ──────────────────
        #dependents_impl

        // ── Model-declared counter-cache specs (#1325) ──────────────────────
        #counter_caches_impl

        // ── Votable reactions (#[votable], #1362) ───────────────────────────
        #votable_items

        // ── Polymorphic comments (#[commentable], #1367) ────────────────────
        #commentable_items

        #string_tenant_deprecation
    }
}
