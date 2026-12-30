use super::args::{
    REFERENCES_ACTION_VALUES, parse_attr_args, validate_field_schema_markers,
    validate_model_renamed_from,
};
use super::association_emit::m2m_mutation_singular;
use super::associations::{
    AssocKind, Association, DependentAction, counter_cache_column, resolve_associations,
    resolve_fk_and_name,
};
use super::classified::validate_encrypted_field;
use super::collaborative::{validate_collaborative_field, validate_translatable_field};
use super::columns::compat_version;
use super::derivation::{
    derivation_fk, derivation_name, derivation_parent_table, resolve_derivations,
};
use super::expand::model_macro;
use super::factory::{excluded_from_new, fake_expr_core, fake_expr_for_field};
use super::field_attrs::{field_already_skips_serialization, is_diesel_option, user_attrs};
use super::filter::{FilterFields, LoweredFilter, filter_field_map, lower_filter};
use super::form::{datetime_local_serde_attr, form_control_tokens, pascal_case};
use super::normalize::{Normalizer, parse_field_normalize, validate_normalize_field};
use super::searchable::{FieldSearchable, is_tenant_id_shaped, parse_field_searchable};
use super::time_fields::{
    JiffTime, TimeColumn, field_decimal_shape, jiff_time_type, legacy_chrono_time_hint,
    time_column_diesel_attr,
};
use super::votable::{VoteAggregate, resolve_votable};
use autumn_macros_support::schema::has_attr;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

// ── Fake integer inference width safety (#1343 FIX4) ──────────────────

#[test]
fn fake_int_ranges_never_truncate_the_cast() {
    // Narrow types must clamp the range to their own maximum so the `as`
    // cast can't wrap (`1000 as u8 == 232`, `1000 as i8 == -24`).
    let expr = |ty: syn::Type| {
        fake_expr_core("count", &ty, None)
            .expect("integer type should infer a fake expr")
            .to_string()
    };

    let i8_expr = expr(syn::parse_quote!(i8));
    assert!(i8_expr.contains("as i8"), "{i8_expr}");
    assert!(
        i8_expr.contains("127i64"),
        "i8 must clamp to i8::MAX: {i8_expr}"
    );

    let u8_expr = expr(syn::parse_quote!(u8));
    assert!(u8_expr.contains("as u8"), "{u8_expr}");
    assert!(
        u8_expr.contains("255i64"),
        "u8 must clamp to u8::MAX: {u8_expr}"
    );

    // Wider types keep the default 1000 upper bound (all fit comfortably).
    for wide in ["i16", "i32", "i64", "u16", "u32", "u64", "usize", "isize"] {
        let ty: syn::Type = syn::parse_str(wide).unwrap();
        let e = expr(ty);
        assert!(e.contains(&format!("as {wide}")), "{e}");
        assert!(e.contains("1000"), "{wide} should keep 1000 default: {e}");
    }

    // 128-bit widths are matched (previously fell through to Default 0).
    let i128_expr = expr(syn::parse_quote!(i128));
    assert!(
        i128_expr.contains("as i128"),
        "i128 must be matched: {i128_expr}"
    );
    let u128_expr = expr(syn::parse_quote!(u128));
    assert!(
        u128_expr.contains("as u128"),
        "u128 must be matched: {u128_expr}"
    );
}

// ── Fake decimal shape (#2597) ─────────────────────────────────────────
// A `#[decimal_shape(precision = p, scale = s)]` field attribute carries
// the generator's declared `decimal{p,s}` into `#[model]`, so the
// factory `.fake()` draws from `fake::decimal_with(p, s)` — values that
// fit the column by construction — instead of the untyped
// `fake::decimal()`.

#[test]
fn decimal_shape_attr_parses_precision_and_scale() {
    let field: syn::Field = syn::parse_quote! {
        #[decimal_shape(precision = 5, scale = 2)]
        pub price: rust_decimal::Decimal
    };
    assert_eq!(field_decimal_shape(&field), Some((5, 2)));
}

#[test]
fn decimal_shape_attr_absent_yields_no_shape() {
    let field: syn::Field = syn::parse_quote! {
        pub price: rust_decimal::Decimal
    };
    assert_eq!(field_decimal_shape(&field), None);
}

#[test]
fn decimal_shape_attr_malformed_falls_back_to_untyped() {
    // The macro must never fail expansion on a best-effort hint: unknown
    // keys, missing values, and non-integer values all fall back to the
    // untyped `fake::decimal()`, exactly as before the attribute existed.
    for tokens in [
        quote! { #[decimal_shape(frobnicate = 1)] pub price: rust_decimal::Decimal },
        quote! { #[decimal_shape(precision = 5)] pub price: rust_decimal::Decimal },
        quote! { #[decimal_shape(precision = "five", scale = 2)] pub price: rust_decimal::Decimal },
    ] {
        let field: syn::Field = syn::parse_quote!(#tokens);
        assert_eq!(
            field_decimal_shape(&field),
            None,
            "malformed attribute must fall back: {tokens}"
        );
    }
}

#[test]
fn decimal_shape_attr_stripped_from_user_attrs() {
    // The marker must not leak onto the generated Diesel query struct —
    // Diesel doesn't understand it.
    let field: syn::Field = syn::parse_quote! {
        #[decimal_shape(precision = 5, scale = 2)]
        pub price: rust_decimal::Decimal
    };
    let attrs = user_attrs(&field);
    assert!(
        attrs.iter().all(|a| !a.path().is_ident("decimal_shape")),
        "`#[decimal_shape]` must be stripped from the query struct's attrs"
    );
}

#[test]
fn shaped_decimal_fake_expr_uses_decimal_with() {
    let ident: syn::Ident = syn::parse_quote!(price);
    let ty: syn::Type = syn::parse_quote!(rust_decimal::Decimal);

    let shaped = fake_expr_for_field(&ident, &ty, Some((5, 2)))
        .expect("Decimal should infer a fake expr")
        .to_string();
    assert!(shaped.contains("decimal_with"), "{shaped}");
    assert!(shaped.contains("5u32"), "{shaped}");
    assert!(shaped.contains("2u32"), "{shaped}");

    let untyped = fake_expr_for_field(&ident, &ty, None)
        .expect("Decimal should infer a fake expr")
        .to_string();
    assert!(!untyped.contains("decimal_with"), "{untyped}");
    assert!(untyped.contains("decimal ()"), "{untyped}");
}

#[test]
fn time_fake_expr_takes_the_whole_second_time_of_a_recent_datetime() {
    let ident: syn::Ident = syn::parse_quote!(opens);
    for ty in [
        syn::parse_quote!(autumn_web::time::civil::Time),
        syn::parse_quote!(Option<civil::Time>),
    ] {
        let expr = fake_expr_for_field(&ident, &ty, None)
            .expect("civil::Time should infer a fake expr")
            .to_string();
        assert!(expr.contains("recent_datetime ()) . time ()"), "{expr}");
        assert!(expr.contains("subsec_nanosecond (0)"), "{expr}");
    }
}

#[test]
fn jiff_fake_exprs_draw_from_recent_datetime() {
    let ident: syn::Ident = syn::parse_quote!(at);
    let expr = |ty: syn::Type| {
        fake_expr_for_field(&ident, &ty, None)
            .expect("a jiff time infers a fake expr")
            .to_string()
    };
    let ts = expr(syn::parse_quote!(autumn_web::time::Timestamp));
    assert!(
        ts.contains(":: autumn_web :: fake :: recent_datetime ()"),
        "{ts}"
    );
    let civil = expr(syn::parse_quote!(civil::DateTime));
    assert!(civil.contains("TimeZone :: UTC . to_datetime"), "{civil}");
    let date = expr(syn::parse_quote!(Option<civil::Date>));
    assert!(date.contains(". date ()"), "{date}");
    assert!(date.starts_with("Some") || date.contains("Some"), "{date}");
}

#[test]
fn shaped_sqlite_decimal_fake_expr_converts() {
    let ident: syn::Ident = syn::parse_quote!(price);
    let ty: syn::Type = syn::parse_quote!(autumn_web::db::sqlite_types::SqliteDecimal);

    let shaped = fake_expr_for_field(&ident, &ty, Some((5, 0)))
        .expect("SqliteDecimal should infer a fake expr")
        .to_string();
    assert!(shaped.contains("decimal_with"), "{shaped}");
    assert!(shaped.contains("into ()"), "{shaped}");
}

#[test]
fn model_macro_emits_decimal_with_for_shaped_field() {
    // End-to-end at the macro level: the generator's attribute flows
    // through `#[model]` into the factory's `.fake()` binding.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Invoice {
                #[id]
                pub id: i64,
                #[decimal_shape(precision = 5, scale = 2)]
                pub amount: rust_decimal::Decimal,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("decimal_with"),
        "shaped decimal field must draw from fake::decimal_with: {generated}"
    );
    // ...and the marker attribute itself must not leak onto the Diesel
    // structs (`cannot find attribute decimal_shape in this scope`).
    assert!(
        !generated.contains("decimal_shape ("),
        "the marker must be consumed, not re-emitted: {generated}"
    );
}

#[test]
fn model_macro_upsert_returns_self_as_select() {
    // #2854: the upsert's RETURNING rows must be decoded against the
    // model's own column list, not the table's physical column order —
    // same positional-decode hazard as the repository reads/writes.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Widget {
                #[id]
                pub id: i64,
                pub name: String,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("returning (Self :: as_select ())"),
        "upsert must return Self::as_select(): {}",
        &generated[..generated.len().min(400)]
    );
}

// ── RED: #[lock_version] detection ────────────────────────────────────
// These tests cover the new `excluded_from_new` behaviour (must also
// exclude `#[lock_version]` fields) and the helper that detects whether
// a field carries the attribute.

// ── Association parsing / convention inference ───────────────────────

#[test]
fn belongs_to_explicit_fk_derives_name_from_fk() {
    let post = syn::parse_quote!(Post);
    let user = syn::parse_quote!(User);
    let (fk, name) = resolve_fk_and_name(AssocKind::BelongsTo, &post, &user, Some("author_id"));
    assert_eq!(fk, "author_id");
    assert_eq!(name, "author");
}

#[test]
fn belongs_to_infers_fk_and_name_from_target() {
    let post = syn::parse_quote!(Post);
    let subreddit = syn::parse_quote!(Subreddit);
    let (fk, name) = resolve_fk_and_name(AssocKind::BelongsTo, &post, &subreddit, None);
    assert_eq!(fk, "subreddit_id");
    assert_eq!(name, "subreddit");
}

#[test]
fn has_many_infers_fk_from_source_and_pluralizes_name() {
    let post = syn::parse_quote!(Post);
    let comment = syn::parse_quote!(Comment);
    let (fk, name) = resolve_fk_and_name(AssocKind::HasMany, &post, &comment, None);
    assert_eq!(fk, "post_id");
    assert_eq!(name, "comments");
}

#[test]
fn has_many_pluralizes_name_with_irregular_rules() {
    // #1753: irregular plurals must use the smart pluraliser, not `{}s`.
    let store = syn::parse_quote!(Store);
    let category = syn::parse_quote!(Category);
    let (fk, name) = resolve_fk_and_name(AssocKind::HasMany, &store, &category, None);
    assert_eq!(fk, "store_id");
    assert_eq!(name, "categories");
}

#[test]
fn has_one_infers_fk_from_source_and_singular_name() {
    let user = syn::parse_quote!(User);
    let profile = syn::parse_quote!(Profile);
    let (fk, name) = resolve_fk_and_name(AssocKind::HasOne, &user, &profile, None);
    assert_eq!(fk, "user_id");
    assert_eq!(name, "profile");
}

#[test]
fn resolve_associations_parses_all_kinds() {
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[belongs_to(User, fk = author_id)]),
        syn::parse_quote!(#[has_many(Comment)]),
        syn::parse_quote!(#[belongs_to(Subreddit)]),
    ];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs.len(), 3);
    assert_eq!(assocs[0].kind, AssocKind::BelongsTo);
    assert_eq!(assocs[0].fk, "author_id");
    assert_eq!(assocs[0].name, "author");
    assert_eq!(assocs[1].kind, AssocKind::HasMany);
    assert_eq!(assocs[1].fk, "post_id");
    assert_eq!(assocs[1].name, "comments");
    assert_eq!(assocs[2].name, "subreddit");
}

#[test]
fn resolve_associations_rejects_unknown_key() {
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[belongs_to(User, bogus = author_id)])];
    assert!(resolve_associations(&model, &attrs).is_err());
}

// ── `dependent` / `on_delete` on model associations (#1738) ──────────
// The model-declared cascade is now wired: the parser RECOGNIZES the
// `dependent = <action>` / `on_delete = <action>` spelling on
// `#[has_many]` / `#[has_one]`, validates the action, and records it on the
// association so `#[model]` can emit the runtime `AutumnDependents` dispatch.
// An unknown action is still rejected; `#[belongs_to]` still errors.

// ── `counter_cache` on `#[belongs_to]` (#1325) ────────────────────────
//
// The attribute parses as a bare flag and as an explicit column, resolves the
// column by the `{snake(child)}_count` convention, and rejects the shapes that
// would silently produce wrong SQL: a counter on the parent's `has_many`, where
// nothing owns the foreign key; a counter over a `through =` join table, where the
// foreign key is a join-table column; a non-identifier column name, since it is
// spliced into `format!`ed SQL; and two legs resolving onto one parent column,
// where both would move it.

/// `resolve_associations`' `Ok` type is not `Debug`, so unwrap the error by
/// matching rather than through `expect_err`.
fn expect_assoc_error(model: &syn::Ident, attrs: &[syn::Attribute]) -> String {
    match resolve_associations(model, attrs) {
        Ok(_) => panic!("expected the association to be rejected"),
        Err(err) => err.to_string(),
    }
}

#[test]
fn counter_cache_bare_flag_derives_the_column_from_the_child() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[belongs_to(Post, counter_cache)])];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs.len(), 1);
    assert!(assocs[0].counter_cache.is_some());
    assert_eq!(
        counter_cache_column(&model, &assocs[0]).as_deref(),
        Some("comment_count"),
        "the default column is singular: {{snake(child)}}_count"
    );
}

#[test]
fn counter_cache_accepts_an_explicit_column() {
    let model: syn::Ident = syn::parse_quote!(Subscription);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[belongs_to(Subreddit, counter_cache = "subscriber_count")])];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(
        counter_cache_column(&model, &assocs[0]).as_deref(),
        Some("subscriber_count")
    );
}

#[test]
fn a_belongs_to_without_counter_cache_records_none() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[belongs_to(Post)])];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert!(assocs[0].counter_cache.is_none());
    assert_eq!(counter_cache_column(&model, &assocs[0]), None);
}

#[test]
fn counter_cache_tenant_is_explicit_and_recorded() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[belongs_to(Post, counter_cache, counter_cache_tenant = "tenant_id")]),
    ];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(
        assocs[0]
            .counter_cache
            .as_ref()
            .and_then(|d| d.tenant_column.clone())
            .as_deref(),
        Some("tenant_id")
    );
}

#[test]
fn counter_cache_defaults_to_no_tenant_predicate() {
    // Not inferred from the child's fields: the parent's schema is invisible
    // here, and guessing would break a tenant-scoped child hanging off a
    // global parent with a hard `column does not exist`.
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[belongs_to(Post, counter_cache)])];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert!(
        assocs[0]
            .counter_cache
            .as_ref()
            .expect("counter cache")
            .tenant_column
            .is_none()
    );
}

#[test]
fn counter_cache_tenant_without_counter_cache_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[belongs_to(Post, counter_cache_tenant = "tenant_id")])];
    let message = expect_assoc_error(&model, &attrs);
    assert!(message.contains("requires `counter_cache`"), "{message}");
}

#[test]
fn counter_cache_on_has_many_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[has_many(Comment, counter_cache)])];
    let message = expect_assoc_error(&model, &attrs);
    assert!(
        message.contains("`#[belongs_to]` option")
            && message.contains("Move it to the child model's"),
        "the error must name the leg to move it to: {message}"
    );
}

#[test]
fn counter_cache_on_a_join_table_association_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[belongs_to(Tag, through = post_tags, counter_cache)])];
    assert!(resolve_associations(&model, &attrs).is_err());
}

#[test]
fn a_non_identifier_counter_cache_column_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[belongs_to(Post, counter_cache = "comment_count; DROP TABLE posts")]),
    ];
    let message = expect_assoc_error(&model, &attrs);
    assert!(message.contains("plain identifier"), "{message}");
}

#[test]
fn two_legs_onto_one_parent_column_collide() {
    // Both legs point at `User` and both default to `message_count`, so
    // every insert would count twice.
    let model: syn::Ident = syn::parse_quote!(Message);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[belongs_to(User, fk = sender_id, name = sender, counter_cache)]),
        syn::parse_quote!(#[belongs_to(User, fk = recipient_id, name = recipient, counter_cache)]),
    ];
    let message = expect_assoc_error(&model, &attrs);
    assert!(message.contains("users.message_count"), "{message}");
}

#[test]
fn two_legs_onto_different_parent_tables_may_share_a_column_name() {
    // `users.message_count` and `rooms.message_count` are different columns
    // on different tables — not a collision.
    let model: syn::Ident = syn::parse_quote!(Message);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[belongs_to(User, fk = sender_id, name = sender, counter_cache)]),
        syn::parse_quote!(#[belongs_to(Room, fk = room_id, counter_cache)]),
    ];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs.len(), 2);
}

// ── `#[derivation]` (#1769) ───────────────────────────────────────────
//
// One declaration produces two lowerings of the same filter: a Rust
// predicate the repository evaluates on a record, and a SQL predicate the
// set-based statements splice. Every row of the lowering table is asserted
// pairwise, because a divergence between the two is exactly the drift this
// feature exists to prevent.

/// Named fields of a struct literal, for building a filter field map.
fn deriv_fields(input: TokenStream) -> Vec<syn::Field> {
    let item: syn::ItemStruct = syn::parse2(input).expect("struct");
    match item.fields {
        syn::Fields::Named(named) => named.named.into_iter().collect(),
        _ => panic!("expected named fields"),
    }
}

/// The filter field map for a struct written inline in a test.
fn deriv_field_map(input: TokenStream) -> FilterFields {
    let fields = deriv_fields(input);
    let refs: Vec<&syn::Field> = fields.iter().collect();
    filter_field_map(&refs)
}

/// Lower `filter` against a one-field child model of the given type.
fn lower_one(ty: &TokenStream, filter: &syn::Expr) -> syn::Result<LoweredFilter> {
    let map = deriv_field_map(quote! { struct C { pub id: i64, pub f: #ty } });
    let model: syn::Ident = syn::parse_quote!(C);
    lower_filter(filter, &model, &map)
}

/// The error message from a filter the grammar must reject.
fn lower_one_err(ty: &TokenStream, filter: &syn::Expr) -> String {
    match lower_one(ty, filter) {
        Ok(_) => panic!("expected the filter to be rejected"),
        Err(err) => err.to_string(),
    }
}

/// The error message from a rejected `#[derivation]` attribute.
fn expect_derivation_error(
    model: &syn::Ident,
    attrs: &[syn::Attribute],
    assocs: &[Association],
) -> String {
    match resolve_derivations(model, attrs, assocs) {
        Ok(_) => panic!("expected the derivation to be rejected"),
        Err(err) => err.to_string(),
    }
}

#[test]
fn filter_bare_bool_field_lowers_to_both() {
    let lowered = lower_one(&quote!(bool), &syn::parse_quote!(f)).expect("lower");
    assert_eq!(lowered.rust.to_string(), quote! { __r.f }.to_string());
    assert_eq!(lowered.sql, "{c}.\"f\" = TRUE");
}

#[test]
fn filter_bare_option_bool_uses_option_semantics() {
    let lowered = lower_one(&quote!(Option<bool>), &syn::parse_quote!(f)).expect("lower");
    assert_eq!(
        lowered.rust.to_string(),
        quote! { __r.f == ::core::option::Option::Some(true) }.to_string()
    );
    assert_eq!(lowered.sql, "{c}.\"f\" = TRUE");
}

#[test]
fn filter_negated_bool_lowers_to_false() {
    let lowered = lower_one(&quote!(bool), &syn::parse_quote!(!f)).expect("lower");
    assert_eq!(lowered.rust.to_string(), quote! { !__r.f }.to_string());
    assert_eq!(lowered.sql, "{c}.\"f\" = FALSE");
}

#[test]
fn filter_negated_option_bool_compares_to_some_false() {
    let lowered = lower_one(&quote!(Option<bool>), &syn::parse_quote!(!f)).expect("lower");
    assert_eq!(
        lowered.rust.to_string(),
        quote! { __r.f == ::core::option::Option::Some(false) }.to_string()
    );
    assert_eq!(lowered.sql, "{c}.\"f\" = FALSE");
}

#[test]
fn filter_bool_literal_comparison_folds_to_the_bare_form() {
    let eq_true = lower_one(&quote!(bool), &syn::parse_quote!(f == true)).expect("lower");
    assert_eq!(eq_true.rust.to_string(), quote! { __r.f }.to_string());
    assert_eq!(eq_true.sql, "{c}.\"f\" = TRUE");

    let eq_false = lower_one(&quote!(bool), &syn::parse_quote!(f == false)).expect("lower");
    assert_eq!(eq_false.rust.to_string(), quote! { !__r.f }.to_string());
    assert_eq!(eq_false.sql, "{c}.\"f\" = FALSE");

    let ne_true = lower_one(&quote!(bool), &syn::parse_quote!(f != true)).expect("lower");
    assert_eq!(ne_true.sql, "{c}.\"f\" = FALSE");
}

#[test]
fn filter_int_comparison_lowers_verbatim() {
    let lowered = lower_one(&quote!(i64), &syn::parse_quote!(f > 3)).expect("lower");
    assert_eq!(lowered.rust.to_string(), quote! { __r.f > 3 }.to_string());
    assert_eq!(lowered.sql, "{c}.\"f\" > 3");
}

#[test]
fn filter_negative_int_literal_is_accepted() {
    let lowered = lower_one(&quote!(i64), &syn::parse_quote!(f >= -5)).expect("lower");
    assert_eq!(lowered.rust.to_string(), quote! { __r.f >= -5 }.to_string());
    assert_eq!(lowered.sql, "{c}.\"f\" >= -5");
}

#[test]
fn filter_option_int_comparison_excludes_null() {
    let lowered = lower_one(&quote!(Option<i64>), &syn::parse_quote!(f > 3)).expect("lower");
    assert_eq!(
        lowered.rust.to_string(),
        quote! { __r.f.is_some_and(|__v| __v > 3) }.to_string()
    );
    assert_eq!(lowered.sql, "{c}.\"f\" > 3");
}

#[test]
fn filter_option_int_inequality_excludes_null() {
    // `__r.f != Some(3)` would count a NULL row, but SQL `f <> 3` is NULL
    // (excluded) for a NULL `f`. `is_some_and` makes the two agree.
    let lowered = lower_one(&quote!(Option<i64>), &syn::parse_quote!(f != 3)).expect("lower");
    assert_eq!(
        lowered.rust.to_string(),
        quote! { __r.f.is_some_and(|__v| __v != 3) }.to_string()
    );
    assert_eq!(lowered.sql, "{c}.\"f\" <> 3");
}

#[test]
fn filter_string_equality_lowers_to_a_quoted_literal() {
    let lowered = lower_one(&quote!(String), &syn::parse_quote!(f == "pub")).expect("lower");
    assert_eq!(
        lowered.rust.to_string(),
        quote! { __r.f == "pub" }.to_string()
    );
    assert_eq!(lowered.sql, "CAST({c}.\"f\" AS TEXT) = 'pub' {bin}");
}

#[test]
fn filter_option_string_equality_uses_as_deref() {
    let lowered =
        lower_one(&quote!(Option<String>), &syn::parse_quote!(f == "pub")).expect("lower");
    assert_eq!(
        lowered.rust.to_string(),
        quote! { __r.f.as_deref() == ::core::option::Option::Some("pub") }.to_string()
    );
    assert_eq!(lowered.sql, "CAST({c}.\"f\" AS TEXT) = 'pub' {bin}");
}

#[test]
fn filter_option_string_inequality_excludes_null() {
    let lowered =
        lower_one(&quote!(Option<String>), &syn::parse_quote!(f != "pub")).expect("lower");
    assert_eq!(
        lowered.rust.to_string(),
        quote! { __r.f.as_deref().is_some_and(|__v| __v != "pub") }.to_string()
    );
    assert_eq!(lowered.sql, "CAST({c}.\"f\" AS TEXT) <> 'pub' {bin}");
}

#[test]
fn filter_string_literal_quote_is_escaped_for_sql() {
    let lowered = lower_one(&quote!(String), &syn::parse_quote!(f == "o'brien")).expect("lower");
    assert_eq!(lowered.sql, "CAST({c}.\"f\" AS TEXT) = 'o''brien' {bin}");
}

#[test]
fn filter_string_literal_with_a_brace_is_rejected() {
    let message = lower_one_err(&quote!(String), &syn::parse_quote!(f == "{c}"));
    assert!(message.contains("placeholder"), "{message}");
}

#[test]
fn filter_option_probes_lower_to_null_predicates() {
    let some = lower_one(&quote!(Option<i64>), &syn::parse_quote!(f.is_some())).expect("lower");
    assert_eq!(
        some.rust.to_string(),
        quote! { __r.f.is_some() }.to_string()
    );
    assert_eq!(some.sql, "{c}.\"f\" IS NOT NULL");

    let none = lower_one(&quote!(Option<i64>), &syn::parse_quote!(f.is_none())).expect("lower");
    assert_eq!(
        none.rust.to_string(),
        quote! { __r.f.is_none() }.to_string()
    );
    assert_eq!(none.sql, "{c}.\"f\" IS NULL");
}

#[test]
fn filter_conjunction_parenthesises_both_sides() {
    let map = deriv_field_map(quote! {
        struct C { pub id: i64, pub published: bool, pub score: i64 }
    });
    let model: syn::Ident = syn::parse_quote!(C);
    let lowered =
        lower_filter(&syn::parse_quote!(published && score > 0), &model, &map).expect("lower");
    assert_eq!(
        lowered.rust.to_string(),
        quote! { (__r.published) && (__r.score > 0) }.to_string()
    );
    assert_eq!(
        lowered.sql,
        "({c}.\"published\" = TRUE) AND ({c}.\"score\" > 0)"
    );
}

#[test]
fn filter_parentheses_are_transparent() {
    let lowered = lower_one(&quote!(bool), &syn::parse_quote!((f))).expect("lower");
    assert_eq!(lowered.rust.to_string(), quote! { __r.f }.to_string());
    assert_eq!(lowered.sql, "{c}.\"f\" = TRUE");
}

#[test]
fn filter_float_literal_is_rejected() {
    let message = lower_one_err(&quote!(i64), &syn::parse_quote!(f > 1.5));
    assert!(message.contains("float"), "{message}");
}

#[test]
fn filter_naming_a_non_field_is_rejected() {
    let message = lower_one_err(&quote!(bool), &syn::parse_quote!(missing));
    assert!(
        message.contains("`missing` is not a field"),
        "the error must name the unknown field: {message}"
    );
}

#[test]
fn filter_over_an_unsupported_field_type_is_rejected() {
    let map = deriv_field_map(quote! {
        struct C { pub id: i64, pub at: civil::DateTime }
    });
    let model: syn::Ident = syn::parse_quote!(C);
    let err = lower_filter(&syn::parse_quote!(at == 1), &model, &map)
        .expect_err("timestamps are outside the filter grammar");
    assert!(err.to_string().contains("`at`"), "{err}");
}

#[test]
fn filter_outside_the_grammar_lists_the_grammar() {
    let message = lower_one_err(&quote!(bool), &syn::parse_quote!(f || f));
    assert!(
        message.contains("field.is_some()") && message.contains("a && b"),
        "the error must list the accepted grammar: {message}"
    );
}

#[test]
fn filter_string_ordering_is_rejected() {
    // Rust compares bytes, SQL compares by collation: the two lowerings
    // would disagree, which is the drift this feature prevents.
    let message = lower_one_err(&quote!(String), &syn::parse_quote!(f > "a"));
    assert!(message.contains("collation"), "{message}");
}

#[test]
fn filter_is_some_on_a_non_option_field_is_rejected() {
    let message = lower_one_err(&quote!(i64), &syn::parse_quote!(f.is_some()));
    assert!(message.contains("not an `Option"), "{message}");
}

#[test]
fn filter_comparison_type_mismatch_is_rejected() {
    let message = lower_one_err(&quote!(i64), &syn::parse_quote!(f == "x"));
    assert!(message.contains("integer"), "{message}");
}

// ── attribute parsing and defaults ────────────────────────────────────

#[test]
fn derivation_defaults_to_count_and_no_filter() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "comment_count")])];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(decls.len(), 1);
    assert_eq!(decls[0].column, "comment_count");
    assert_eq!(decls[0].transform.as_source(), "count");
    assert!(decls[0].filter.is_none());
    assert!(decls[0].name.is_none());
}

#[test]
fn derivation_name_defaults_to_parent_table_and_column() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "published_comment_count")])];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(
        derivation_name(&decls[0], "posts"),
        "posts.published_comment_count"
    );
}

#[test]
fn derivation_name_override_is_recorded() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", name = "posts.custom")])];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(derivation_name(&decls[0], "posts"), "posts.custom");
}

#[test]
fn derivation_fk_defaults_to_the_belongs_to_leg() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let assoc_attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[belongs_to(Post, fk = article_id)])];
    let assocs = resolve_associations(&model, &assoc_attrs).expect("assocs");
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[derivation(Post, column = "c")])];
    let decls = resolve_derivations(&model, &attrs, &assocs).expect("parse ok");
    assert_eq!(
        derivation_fk(&model, &decls[0], &assocs).expect("resolved"),
        "article_id"
    );
}

#[test]
fn derivation_fk_falls_back_to_the_convention() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[derivation(Post, column = "c")])];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(
        derivation_fk(&model, &decls[0], &[]).expect("resolved"),
        "post_id"
    );
}

#[test]
fn derivation_fk_override_wins() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", fk = article_id)])];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(
        derivation_fk(&model, &decls[0], &[]).expect("resolved"),
        "article_id"
    );
}

#[test]
fn derivation_sum_transform_is_recorded() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "s", transform = sum(score))])];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(decls[0].transform.as_source(), "sum(score)");
}

#[test]
fn derivation_sum_transform_rejects_anything_after_the_field() {
    // `sum(score + bonus)` must not be read as `sum(score)`: the maintained
    // aggregate would silently differ from what the source says.
    let model: syn::Ident = syn::parse_quote!(Comment);
    for attr in [
        quote! { #[derivation(Post, column = "s", transform = sum(score + bonus))] },
        quote! { #[derivation(Post, column = "s", transform = sum(score, bonus))] },
    ] {
        let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#attr)];
        let Err(err) = resolve_derivations(&model, &attrs, &[]) else {
            panic!("extra tokens inside sum(...) must be an error")
        };
        assert!(err.to_string().contains("exactly one field name"), "{err}");
    }
}

#[test]
fn derivation_tenant_column_is_recorded() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", tenant = "tenant_id")])];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(decls[0].tenant_column.as_deref(), Some("tenant_id"));
}

#[test]
fn derivation_unknown_key_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", wat = "x")])];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("column = "), "{message}");
}

#[test]
fn derivation_without_a_column_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[derivation(Post)])];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("`column = \"<column>\"`"), "{message}");
}

#[test]
fn derivation_non_identifier_column_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c; DROP TABLE posts")])];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("plain identifier"), "{message}");
}

#[test]
fn derivation_unknown_transform_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", transform = avg(score))])];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("`count`"), "{message}");
}

#[test]
fn two_derivations_onto_one_parent_column_collide() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[derivation(Post, column = "c", filter = published)]),
        syn::parse_quote!(#[derivation(Post, column = "c")]),
    ];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("posts.c"), "{message}");
}

#[test]
fn a_derivation_colliding_with_a_counter_cache_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let assoc_attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[belongs_to(Post, counter_cache)])];
    let assocs = resolve_associations(&model, &assoc_attrs).expect("assocs");
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "comment_count")])];
    let message = expect_derivation_error(&model, &attrs, &assocs);
    assert!(
        message.contains("posts.comment_count") && message.contains("counter_cache"),
        "{message}"
    );
}

#[test]
fn two_derivations_onto_different_parents_may_share_a_column_name() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[derivation(Post, column = "c")]),
        syn::parse_quote!(#[derivation(Team, column = "c")]),
    ];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(decls.len(), 2);
}

// ── #1769 review follow-ups (M1-M12) ──────────────────────────────────

#[test]
fn filter_on_a_raw_identifier_field_names_the_plain_column() {
    // `r#type` is the Rust spelling; the column is `type`.
    let map = deriv_field_map(quote! { struct C { pub id: i64, pub r#type: String } });
    let model: syn::Ident = syn::parse_quote!(C);
    let filter: syn::Expr = syn::parse_quote!(r#type == "post");
    let lowered = lower_filter(&filter, &model, &map).expect("lower");
    assert_eq!(lowered.sql, "CAST({c}.\"type\" AS TEXT) = 'post' {bin}");
}

#[test]
fn filter_on_a_diesel_renamed_field_is_rejected() {
    let map = deriv_field_map(quote! {
        struct C {
            pub id: i64,
            #[diesel(column_name = is_live)]
            pub published: bool,
        }
    });
    let model: syn::Ident = syn::parse_quote!(C);
    let filter: syn::Expr = syn::parse_quote!(published);
    let message = match lower_filter(&filter, &model, &map) {
        Ok(_) => panic!("expected the renamed field to be rejected"),
        Err(err) => err.to_string(),
    };
    assert!(message.contains("column_name"), "{message}");
}

#[test]
fn filter_comparison_over_narrow_integers_lowers_to_both() {
    for ty in [quote!(i8), quote!(i16), quote!(i32)] {
        let lowered = lower_one(&ty, &syn::parse_quote!(f >= 3)).expect("lower");
        assert_eq!(lowered.rust.to_string(), quote! { __r.f >= 3 }.to_string());
        assert_eq!(lowered.sql, "{c}.\"f\" >= 3");
    }
}

#[test]
fn filter_string_literal_with_a_backslash_is_rejected() {
    let message = lower_one_err(&quote!(String), &syn::parse_quote!(f == "a\\b"));
    assert!(message.contains("backslash"), "{message}");
}

#[test]
fn filter_string_literal_with_a_control_character_is_rejected() {
    let message = lower_one_err(&quote!(String), &syn::parse_quote!(f == "a\u{0}b"));
    assert!(message.contains("backslash"), "{message}");
}

#[test]
fn derivation_parent_table_override_is_recorded() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", parent_table = "articles")])];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(derivation_parent_table(&decls[0]), "articles");
    assert_eq!(
        derivation_name(&decls[0], &derivation_parent_table(&decls[0])),
        "articles.c"
    );
}

#[test]
fn derivation_parent_table_defaults_to_the_inferred_name() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[derivation(Post, column = "c")])];
    let decls = resolve_derivations(&model, &attrs, &[]).expect("parse ok");
    assert_eq!(derivation_parent_table(&decls[0]), "posts");
}

#[test]
fn derivation_parent_table_must_be_a_plain_identifier() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[derivation(Post, column = "c", parent_table = "posts; DROP TABLE posts")]),
    ];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("plain identifier"), "{message}");
}

#[test]
fn derivation_duplicate_key_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "a", column = "b")])];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("duplicate `column"), "{message}");
}

#[test]
fn derivation_fk_must_be_a_plain_identifier() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[derivation(Post, column = "c", fk = "post_id; DROP TABLE posts")]),
    ];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("plain identifier"), "{message}");
}

#[test]
fn derivation_empty_name_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", name = "")])];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("empty"), "{message}");
}

#[test]
fn derivation_overlong_name_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let long = "n".repeat(129);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", name = #long)])];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("128"), "{message}");
}

#[test]
fn derivation_name_under_the_parking_prefix_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", name = "parked::c")])];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("reserved"), "{message}");
}

#[test]
fn derivation_name_with_a_control_character_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", name = "a\nb")])];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("control"), "{message}");
}

#[test]
fn derivation_ambiguous_default_fk_is_rejected() {
    // Two legs to one parent and no `fk =`: the macro must not guess.
    let model: syn::Ident = syn::parse_quote!(Comment);
    let assoc_attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[belongs_to(Post, fk = post_id, name = post)]),
        syn::parse_quote!(#[belongs_to(Post, fk = origin_id, name = origin)]),
    ];
    let assocs = resolve_associations(&model, &assoc_attrs).expect("assocs");
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[derivation(Post, column = "c")])];
    let decls = resolve_derivations(&model, &attrs, &assocs).expect("parse ok");
    let message = match derivation_fk(&model, &decls[0], &assocs) {
        Ok(fk) => panic!("expected an ambiguity error, got `{fk}`"),
        Err(err) => err.to_string(),
    };
    assert!(
        message.contains("post_id") && message.contains("origin_id"),
        "both candidate keys must be named: {message}"
    );
}

#[test]
fn derivation_ambiguous_default_fk_is_resolved_by_the_override() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let assoc_attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[belongs_to(Post, fk = post_id, name = post)]),
        syn::parse_quote!(#[belongs_to(Post, fk = origin_id, name = origin)]),
    ];
    let assocs = resolve_associations(&model, &assoc_attrs).expect("assocs");
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[derivation(Post, column = "c", fk = origin_id)])];
    let decls = resolve_derivations(&model, &attrs, &assocs).expect("parse ok");
    assert_eq!(
        derivation_fk(&model, &decls[0], &assocs).expect("resolved"),
        "origin_id"
    );
}
// ── emission ──────────────────────────────────────────────────────────

/// Expand `#[model]` over a child model carrying one `#[derivation]`.
fn derivation_model_output(attrs: &TokenStream, body: &TokenStream) -> String {
    model_macro(
        TokenStream::new(),
        quote! {
            #attrs
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
                pub published: bool,
                pub score: i32,
                #body
            }
        },
    )
    .to_string()
}

#[test]
fn model_emits_a_derivation_static_and_registers_it() {
    let generated = derivation_model_output(
        &quote! {
            #[derivation(Post, column = "published_comment_count", filter = published)]
        },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("__AUTUMN_DERIVATION_Comment_0"),
        "the definition static must be named per model and index: {generated}"
    );
    assert!(
        generated.contains("DerivationDescriptor"),
        "the definition must be submitted to the inventory registry: {generated}"
    );
    assert!(
        generated.contains("\"posts.published_comment_count\""),
        "the default name is `{{parent_table}}.{{column}}`: {generated}"
    );
    assert!(
        generated.contains("\" AND ({c}.\\\"published\\\" = TRUE)\""),
        "the emitted filter SQL must carry the alias placeholder: {generated}"
    );
    assert!(
        generated.contains("__autumn_derivation_contrib_0"),
        "the Rust contribution must be emitted as a plain fn: {generated}"
    );
}

#[test]
fn model_emits_a_sum_contribution() {
    let generated = derivation_model_output(
        &quote! {
            #[derivation(Post, column = "visible_score", transform = sum(score), filter = published)]
        },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("\"{c}.\\\"score\\\"\""),
        "the contribution SQL must name the summed column: {generated}"
    );
    assert!(
        generated.contains("i64 :: from (__r . score)"),
        "the Rust contribution must widen the summed field: {generated}"
    );
}

#[test]
fn model_derivation_cannot_maintain_the_parent_primary_key() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Post, column = "id", fk = post_id)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot maintain `posts.id`"),
        "the parent primary key is not a maintainable column: {generated}"
    );
}

#[test]
fn model_derivation_cannot_maintain_an_overridden_parent_primary_key() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Post, column = "post_uuid", parent_pk = "post_uuid", fk = post_id)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot maintain `posts.post_uuid`"),
        "the overridden parent primary key is not a maintainable column: {generated}"
    );
}

fn expand(attrs: TokenStream, item: TokenStream) -> String {
    model_macro(attrs, item).to_string()
}

/// #3033: a renamed `#[id]` field keys upserts and parent-side loaders.
#[test]
fn renamed_id_field_keys_upsert_and_loaders() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[has_many(Comment)]
            pub struct Post {
                #[id]
                pub post_uuid: i64,
                pub title: String,
            }
        },
    );
    assert!(
        generated.contains("on_conflict (posts :: post_uuid)"),
        "upsert must conflict on the key column: {generated}"
    );
    assert!(
        generated.contains("__r . post_uuid"),
        "the loader must read the key field: {generated}"
    );
    assert!(
        !generated.contains("posts :: id") && !generated.contains("__r . id"),
        "no hard-coded `id` may remain: {generated}"
    );
}

/// #3033: a renamed column on an `id` field keys SQL by the column.
#[test]
fn renamed_id_column_keys_upsert() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            pub struct Post {
                #[id]
                #[diesel(column_name = post_uuid)]
                pub id: i64,
                pub title: String,
            }
        },
    );
    assert!(
        generated.contains("on_conflict (posts :: post_uuid)"),
        "upsert must conflict on the column: {generated}"
    );
    assert!(
        !generated.contains("posts :: id"),
        "no hard-coded `id` column may remain: {generated}"
    );
}

/// #3033: `references` steers the `belongs_to` loader.
#[test]
fn references_steers_the_belongs_to_loader() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, references = "post_uuid")]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    );
    assert!(
        generated.contains("posts :: post_uuid . eq_any"),
        "the loader must filter on the referenced column: {generated}"
    );
    assert!(
        !generated.contains("__child . id"),
        "the loader must not read the parent's `id` field: {generated}"
    );
}

/// #3033: `references` is the counter cache's default parent key.
#[test]
fn references_is_the_counter_cache_parent_key() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, references = "post_uuid", counter_cache)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    );
    assert!(
        generated.contains("parent_pk : \"post_uuid\""),
        "the counter cache must address the referenced key: {generated}"
    );
}

/// #3033: a derivation inherits `references` from its leg.
#[test]
fn derivation_inherits_references() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, references = "post_uuid")]
            #[derivation(Post, column = "total", transform = count)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    );
    assert!(
        generated.contains("parent_pk : \"post_uuid\""),
        "the derivation must address the referenced key: {generated}"
    );
}

#[test]
fn references_conflicting_with_parent_pk_is_rejected() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, references = "a", counter_cache, parent_pk = "b")]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    );
    assert!(
        generated.contains("conflicts with `references"),
        "{generated}"
    );
}

#[test]
fn derivation_parent_pk_conflicting_with_references_is_rejected() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, references = "a")]
            #[derivation(Post, column = "total", parent_pk = "b")]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    );
    assert!(
        generated.contains("conflicts with `references"),
        "{generated}"
    );
}

#[test]
fn references_is_only_valid_on_belongs_to() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[has_many(Comment, references = "a")]
            pub struct Post {
                #[id]
                pub id: i64,
            }
        },
    );
    assert!(
        generated.contains("only valid on `belongs_to`"),
        "{generated}"
    );
}

#[test]
fn counter_cache_parent_pk_still_steers_the_loader() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, counter_cache, parent_pk = "post_uuid")]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    );
    assert!(
        generated.contains("posts :: post_uuid . eq_any"),
        "{generated}"
    );
}

#[test]
fn id_keyed_model_expansion_is_unchanged() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[has_many(Comment)]
            #[has_one(Profile)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    );
    assert!(
        generated.contains("on_conflict (posts :: id)"),
        "{generated}"
    );
    assert!(generated.contains("__r . id"), "{generated}");
}

#[test]
fn no_id_attribute_keeps_the_historical_id_key() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            pub struct Post {
                pub author_id: i64,
                pub id: i64,
            }
        },
    );
    assert!(
        generated.contains("on_conflict (posts :: id)"),
        "{generated}"
    );
}

#[test]
fn raw_ident_key_is_spliced_raw() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[has_many(Comment)]
            pub struct Post {
                #[id]
                pub r#type: i64,
                pub title: String,
            }
        },
    );
    assert!(
        generated.contains("on_conflict (posts :: r#type)"),
        "{generated}"
    );
    assert!(generated.contains("__r . r#type"), "{generated}");
}

#[test]
fn has_one_and_through_loaders_read_the_key_field() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            #[has_one(Profile)]
            #[has_many(Tag, through = post_tags)]
            pub struct Post {
                #[id]
                pub post_uuid: i64,
                pub title: String,
            }
        },
    );
    assert!(
        generated.matches("__r . post_uuid").count() >= 4,
        "{generated}"
    );
    assert!(!generated.contains("__r . id"), "{generated}");
}

#[test]
fn renamed_column_keys_list_sort() {
    let generated = expand(
        TokenStream::new(),
        quote! {
            pub struct Post {
                #[id]
                #[diesel(column_name = post_uuid)]
                pub id: i64,
                pub title: String,
            }
        },
    );
    assert!(
        generated.contains("order (posts :: post_uuid . desc ())"),
        "{generated}"
    );
}

/// With the key overridden, a plain `id` column on the parent is just a
/// column, so maintaining it is not rejected as the primary key.
#[test]
fn model_derivation_may_maintain_id_when_the_parent_key_is_overridden() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Post, column = "id", parent_pk = "post_uuid", fk = post_id)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        !generated.contains("cannot maintain"),
        "`id` is not the parent's key here: {generated}"
    );
}

/// #2662: a counter-cached `belongs_to` whose parent is keyed on
/// `parent_pk` must preload through that column: neither `posts::id` nor
/// the parent's `.id` field exists on such a parent.
#[test]
fn belongs_to_preload_keys_on_an_overridden_parent_pk() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, counter_cache, parent_pk = "post_uuid")]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("posts :: post_uuid . eq_any (__keys)"),
        "the preload must filter on the parent's key column: {generated}"
    );
    assert!(
        !generated.contains("posts :: id . eq_any"),
        "the hard-coded `id` filter must not survive the override: {generated}"
    );
    assert!(
        !generated.contains("__child . id"),
        "the loader must not read the parent's `.id` field: {generated}"
    );
}

/// Without the override the preload is the historical `id`-keyed loader.
#[test]
fn belongs_to_preload_defaults_to_the_id_key() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, counter_cache)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("posts :: id . eq_any (__keys)"),
        "{generated}"
    );
    assert!(generated.contains("__child . id"), "{generated}");
}

#[test]
fn model_counter_cache_cannot_maintain_the_parent_primary_key() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, counter_cache = "post_uuid", parent_pk = "post_uuid")]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot maintain `posts.post_uuid`"),
        "the parent primary key is not a counter column: {generated}"
    );
}

#[test]
fn model_tenant_id_field_claims_its_column() {
    // The tenant discriminator is a maintained column in the registry's
    // sense: a derivation onto it would move the parent between tenants,
    // so a model carrying one claims it whether or not it keeps a counter
    // cache of its own.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Doc {
                #[id]
                pub id: i64,
                pub tenant_id: Option<String>,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("CounterCacheClaim") && generated.contains("column : \"tenant_id\""),
        "a `tenant_id` field must claim its column: {generated}"
    );
    let without = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Doc {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    )
    .to_string();
    assert!(
        !without.contains("CounterCacheClaim"),
        "a model with neither token nor tenant claims nothing: {without}"
    );
}

#[test]
fn model_deleted_at_field_claims_its_column_and_is_not_a_derivation_target() {
    // The soft-delete marker is a maintained column in the registry's
    // sense: a value written into it hides the parent from every
    // soft-deleting read.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Doc {
                #[id]
                pub id: i64,
                pub deleted_at: Option<civil::DateTime>,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("CounterCacheClaim") && generated.contains("column : \"deleted_at\""),
        "a `deleted_at` field must claim its column: {generated}"
    );
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Post, column = "deleted_at", fk = post_id)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot maintain `posts.deleted_at`"),
        "the soft-delete marker is not a maintainable column: {generated}"
    );
}

#[test]
fn model_derivation_cannot_maintain_the_parent_tenant_id() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Post, column = "tenant_id", fk = post_id)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot maintain `posts.tenant_id`"),
        "the tenant discriminator is not a maintainable column: {generated}"
    );
}

#[test]
fn model_derivation_tenant_reads_the_child_tenant_as_text() {
    // The pre-update capture reads the tenant with `CAST(... AS TEXT)`, and
    // the record side must spell it the same way, so the accessor is
    // emitted for integer and string fields (`Option` forwarded) and a
    // field of any other type is rejected.
    for ty in [quote! { i64 }, quote! { String }, quote! { Option<String> }] {
        let generated = model_macro(
            TokenStream::new(),
            quote! {
                #[derivation(Post, column = "reaction_count", fk = post_id, tenant = "org_id")]
                pub struct Reaction {
                    #[id]
                    pub id: i64,
                    pub post_id: i64,
                    pub org_id: #ty,
                }
            },
        )
        .to_string();
        assert!(
            generated.contains("tenant_of : :: core :: option :: Option :: Some"),
            "a readable tenant field gets an accessor: {generated}"
        );
    }
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Post, column = "reaction_count", fk = post_id, tenant = "flag")]
            pub struct Reaction {
                #[id]
                pub id: i64,
                pub post_id: i64,
                pub flag: bool,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("must be an integer or `String` field"),
        "a tenant the maintenance cannot read as text is rejected: {generated}"
    );
    // A plain counter cache with a tenant it cannot read keeps its SQL:
    // no accessor, no capture of the tenant.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, counter_cache, counter_cache_tenant = "tenant_id")]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("tenant_of : :: core :: option :: Option :: None"),
        "a leg without the field reads no tenant: {generated}"
    );
}

#[test]
fn model_lock_version_claim_names_the_physical_column() {
    // The registry matches a derivation's `column` against the claim by
    // database name, so a `#[diesel(column_name)]` rename must be resolved
    // rather than recorded under the Rust field name.
    for rename in [quote! { revision }, quote! { "revision" }] {
        let generated = model_macro(
            TokenStream::new(),
            quote! {
                pub struct Doc {
                    #[id]
                    pub id: i64,
                    #[lock_version]
                    #[diesel(column_name = #rename)]
                    pub version: i64,
                }
            },
        )
        .to_string();
        assert!(
            generated.contains("column : \"revision\""),
            "the claim must carry the physical column: {generated}"
        );
        assert!(
            !generated.contains("column : \"version\""),
            "the Rust field name is not a column on the table: {generated}"
        );
    }
    let plain = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Doc {
                #[id]
                pub id: i64,
                #[lock_version]
                pub r#version: i64,
            }
        },
    )
    .to_string();
    assert!(
        plain.contains("column : \"version\""),
        "an unrenamed token claims its (unrawed) field name: {plain}"
    );
}

#[test]
fn model_self_referential_derivation_cannot_maintain_its_fk_or_tenant() {
    // The grouping key and the tenant discriminator are implicit sources:
    // every aggregate reads them, so maintaining one onto the same table
    // would re-parent the row behind the repository's back.
    for (attr, role) in [
        (
            quote! { #[derivation(Node, column = "parent_id", fk = parent_id)] },
            "foreign key",
        ),
        (
            quote! { #[derivation(Node, column = "org_id", fk = parent_id, tenant = "org_id")] },
            "tenant column",
        ),
    ] {
        let generated = model_macro(
            TokenStream::new(),
            quote! {
                #attr
                pub struct Node {
                    #[id]
                    pub id: i64,
                    pub parent_id: Option<i64>,
                    pub org_id: i64,
                }
            },
        )
        .to_string();
        assert!(
            generated.contains(&format!("cannot maintain its {role}")),
            "{role} is an implicit source of every contribution: {generated}"
        );
    }
    // The same declaration onto another table is fine: the parent's
    // `parent_id` is an ordinary column there.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Post, column = "parent_id", fk = parent_id)]
            pub struct Node {
                #[id]
                pub id: i64,
                pub parent_id: Option<i64>,
            }
        },
    )
    .to_string();
    assert!(
        !generated.contains("cannot maintain its"),
        "only a self-referential derivation reads the column it maintains: {generated}"
    );
}

#[test]
fn model_derivation_cannot_read_a_column_another_maintainer_writes_on_its_table() {
    // `child_score` is maintained on `nodes` by direct SQL, so a sibling
    // reading it (as a sum, or in a filter, onto its own table or another)
    // would see it move with no delta carrying the change up.
    for (second, target) in [
        (
            quote! { #[derivation(Node, column = "grand_score", fk = parent_id, transform = sum(child_score))] },
            "sum onto the same table",
        ),
        (
            quote! { #[derivation(Node, column = "hot_children", fk = parent_id, filter = child_score > 0)] },
            "filter onto the same table",
        ),
        (
            quote! { #[derivation(Tree, column = "total_score", fk = tree_id, transform = sum(child_score))] },
            "sum onto another table",
        ),
    ] {
        let generated = model_macro(
            TokenStream::new(),
            quote! {
                #[derivation(Node, column = "child_score", fk = parent_id, transform = sum(score))]
                #second
                pub struct Node {
                    #[id]
                    pub id: i64,
                    pub parent_id: Option<i64>,
                    pub tree_id: i64,
                    pub score: i64,
                    pub child_score: i64,
                }
            },
        )
        .to_string();
        assert!(
            generated.contains("cannot read `child_score` as a source")
                && generated.contains("another `#[derivation]` of this model"),
            "{target}: {generated}"
        );
    }
    // A `counter_cache` leg back onto the same table maintains its column
    // the same way.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[belongs_to(Node, fk = parent_id, counter_cache = "reply_count")]
            #[derivation(Node, column = "weighted", fk = parent_id, transform = sum(reply_count))]
            pub struct Node {
                #[id]
                pub id: i64,
                pub parent_id: Option<i64>,
                pub reply_count: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot read `reply_count` as a source")
            && generated.contains("a `counter_cache` of this model"),
        "{generated}"
    );
}

#[test]
fn model_derivation_cannot_group_or_scope_by_a_column_a_sibling_maintains() {
    // The grouping key and the tenant column are read implicitly by every
    // aggregate, so a sibling maintaining one is the same hole.
    for (attrs, source) in [
        (
            quote! {
                #[derivation(Node, column = "parent_id", fk = tree_id)]
                #[derivation(Node, column = "child_count", fk = parent_id)]
            },
            "parent_id",
        ),
        (
            quote! {
                #[derivation(Node, column = "org_id", fk = parent_id)]
                #[derivation(Tree, column = "node_count", fk = tree_id, tenant = "org_id")]
            },
            "org_id",
        ),
    ] {
        let generated = model_macro(
            TokenStream::new(),
            quote! {
                #attrs
                pub struct Node {
                    #[id]
                    pub id: i64,
                    pub parent_id: Option<i64>,
                    pub tree_id: i64,
                    pub org_id: i64,
                }
            },
        )
        .to_string();
        assert!(
            generated.contains(&format!("cannot read `{source}` as a source")),
            "{source} is an implicit source: {generated}"
        );
    }
    // Reading a column nothing maintains, next to a maintained one, is fine.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Node, column = "child_score", fk = parent_id, transform = sum(score))]
            #[derivation(Node, column = "child_count", fk = parent_id, filter = score > 0)]
            pub struct Node {
                #[id]
                pub id: i64,
                pub parent_id: Option<i64>,
                pub score: i64,
                pub child_score: i64,
            }
        },
    )
    .to_string();
    assert!(
        !generated.contains("as a source"),
        "two derivations over an unmaintained source coexist: {generated}"
    );
}

#[test]
fn model_derivation_spec_names_the_physical_pk_and_fk_columns() {
    // `#[diesel(column_name = ...)]` on the `#[id]` or `fk` field renames
    // the database column; the spec reaches SQL under the physical name.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Post, column = "reaction_count", fk = article)]
            pub struct Reaction {
                #[id]
                #[diesel(column_name = reaction_id)]
                pub id: i64,
                #[diesel(column_name = "article_id")]
                pub article: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("child_pk : \"reaction_id\""),
        "the child primary key is spelled physically: {generated}"
    );
    assert!(
        generated.contains("fk_column : \"article_id\""),
        "the foreign key is spelled physically: {generated}"
    );
    assert!(
        !generated.contains("child_pk : \"id\"") && !generated.contains("fk_column : \"article\""),
        "no Rust-named column reaches SQL: {generated}"
    );
}

#[test]
fn derivation_parent_pk_override_reaches_def_and_spec() {
    // #2662: the override must reach both the registered `DerivationDef`
    // (what the drift probe and recompute read) and the
    // `CounterCacheSpec` (what the live mutation paths read).
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "comment_count", parent_pk = "post_uuid")] },
        &TokenStream::new(),
    );
    assert_eq!(
        generated.matches("parent_pk : \"post_uuid\"").count(),
        2,
        "the override must reach the def and the spec: {generated}"
    );
    assert!(
        !generated.contains("parent_pk : \"id\""),
        "the hard-coded default must not survive an override: {generated}"
    );
}

#[test]
fn derivation_parent_pk_defaults_to_id() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "comment_count")] },
        &TokenStream::new(),
    );
    assert_eq!(
        generated.matches("parent_pk : \"id\"").count(),
        2,
        "without the override the historical default holds in def and spec: {generated}"
    );
}

#[test]
fn derivation_duplicate_parent_pk_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(
        #[derivation(Post, column = "comment_count", parent_pk = "a", parent_pk = "b")]
    )];
    let message = expect_derivation_error(&model, &attrs, &[]);
    assert!(message.contains("duplicate"), "{message}");
}

#[test]
fn model_self_referential_derivation_cannot_read_the_column_it_maintains() {
    // Onto its own table, summing (or filtering on) the maintained column
    // would make a row's new aggregate change its own contribution to its
    // parent with no hook to carry that change up.
    for attr in [
        quote! { #[derivation(Node, column = "score", fk = parent_id, transform = sum(score))] },
        quote! { #[derivation(Node, column = "score", fk = parent_id, filter = score > 0)] },
    ] {
        let generated = model_macro(
            TokenStream::new(),
            quote! {
                #attr
                pub struct Node {
                    #[id]
                    pub id: i64,
                    pub parent_id: Option<i64>,
                    pub score: i64,
                }
            },
        )
        .to_string();
        assert!(
            generated.contains("cannot read the column it maintains"),
            "{generated}"
        );
    }
    // Reading another column of its own table is fine.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[derivation(Node, column = "score", fk = parent_id, transform = sum(weight))]
            pub struct Node {
                #[id]
                pub id: i64,
                pub parent_id: Option<i64>,
                pub score: i64,
                pub weight: i64,
            }
        },
    )
    .to_string();
    assert!(
        !generated.contains("compile_error"),
        "a self-referential derivation over another column expands: {generated}"
    );
}

#[test]
fn model_counter_cache_spec_carries_neutral_derivation_fields() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, counter_cache)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("contrib_sql : \"1\""),
        "a counter cache contributes 1 per row: {generated}"
    );
    assert!(
        generated.contains("filter_sql : \"\""),
        "a counter cache has no filter, so its SQL stays byte-identical: {generated}"
    );
    assert!(
        generated.contains("derivation : :: core :: option :: Option :: None"),
        "a counter cache is not a derivation: {generated}"
    );
}

#[test]
fn counter_cache_parent_pk_override_reaches_the_spec() {
    // #2662: a parent whose `#[id]` field is not named `id` (or is renamed
    // with `#[diesel(column_name)]`) names its key explicitly, and the
    // maintenance SQL addresses it instead of the hard-coded `"id"`.
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, counter_cache, parent_pk = "post_uuid")]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("parent_pk : \"post_uuid\""),
        "the override must reach the spec: {generated}"
    );
    assert!(
        !generated.contains("parent_pk : \"id\""),
        "the hard-coded default must not survive an override: {generated}"
    );
}

#[test]
fn counter_cache_parent_pk_defaults_to_id() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            #[belongs_to(Post, counter_cache)]
            pub struct Comment {
                #[id]
                pub id: i64,
                pub post_id: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("parent_pk : \"id\""),
        "without the override the historical default holds: {generated}"
    );
}

#[test]
fn counter_cache_parent_pk_without_counter_cache_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Comment);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[belongs_to(Post, parent_pk = "post_uuid")])];
    let message = expect_assoc_error(&model, &attrs);
    assert!(message.contains("requires `counter_cache`"), "{message}");
}

#[test]
fn derivation_parent_table_is_declared_as_a_graph_relation() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "comment_count")] },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("relations : & [\"posts\"]"),
        "the maintained parent table must appear in the architecture graph: {generated}"
    );
}

#[test]
fn derivation_attribute_is_stripped_from_the_generated_struct() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "comment_count")] },
        &TokenStream::new(),
    );
    assert!(
        !generated.contains("# [derivation"),
        "`#[derivation]` is consumed by `#[model]`: {generated}"
    );
}

#[test]
fn derivation_sum_over_a_non_integer_field_is_rejected() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", transform = sum(published))] },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("compile_error"),
        "summing a bool must be a compile error: {generated}"
    );
    assert!(generated.contains("integer"), "{generated}");
}

#[test]
fn derivation_sum_over_an_option_field_is_rejected() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", transform = sum(bonus))] },
        &quote! { pub bonus: Option<i64>, },
    );
    assert!(
        generated.contains("compile_error"),
        "summing a nullable field must be a compile error: {generated}"
    );
}

#[test]
fn derivation_over_a_missing_foreign_key_is_rejected() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Team, column = "c")] },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("compile_error") && generated.contains("team_id"),
        "the missing foreign key must be named: {generated}"
    );
}

#[test]
fn model_emits_a_phantom_data_guard_for_the_parent_type() {
    // The parent type is otherwise never named in the expansion, so a typo
    // would compile and only fail at run time.
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "comment_count")] },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("PhantomData < Post >"),
        "the parent type must be type-checked: {generated}"
    );
}

#[test]
fn model_emits_the_parent_table_override() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", parent_table = "articles")] },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("parent_table : \"articles\""),
        "the override must reach the spec and the definition: {generated}"
    );
    assert!(
        generated.contains("\"articles.c\""),
        "the default name must use the overridden table: {generated}"
    );
    assert!(
        generated.contains("relations : & [\"articles\"]"),
        "the graph relation must use the overridden table: {generated}"
    );
}

#[test]
fn derivation_tenant_reaches_both_the_spec_and_the_definition() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", tenant = "tenant_id")] },
        &quote! { pub tenant_id: i64, },
    );
    let occurrences = generated
        .matches("tenant_column : :: core :: option :: Option :: Some (\"tenant_id\")")
        .count();
    assert_eq!(
        occurrences, 2,
        "the tenant column belongs to both the spec and the definition: {generated}"
    );
}

#[test]
fn derivation_tenant_must_name_a_field_of_the_child() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", tenant = "tenant_id")] },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("compile_error") && generated.contains("tenant_id"),
        "the maintenance scopes by a child column, so it must exist: {generated}"
    );
}

#[test]
fn model_emits_a_bare_read_for_an_i64_sum() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", transform = sum(weight))] },
        &quote! { pub weight: i64, },
    );
    assert!(
        generated.contains("__r . weight"),
        "an i64 field needs no widening: {generated}"
    );
    assert!(
        !generated.contains("i64 :: from"),
        "`i64::from` is for the narrow widths only: {generated}"
    );
}

#[test]
fn derivation_sum_over_the_primary_key_is_rejected() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", transform = sum(id))] },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("compile_error") && generated.contains("primary key"),
        "summing the primary key is never an aggregate: {generated}"
    );
}

#[test]
fn derivation_sum_over_the_foreign_key_is_rejected() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", transform = sum(post_id))] },
        &TokenStream::new(),
    );
    assert!(
        generated.contains("compile_error") && generated.contains("foreign key"),
        "summing the foreign key restates the parent id: {generated}"
    );
}

#[test]
fn derivation_sum_over_a_diesel_renamed_field_is_rejected() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", transform = sum(weight))] },
        &quote! {
            #[diesel(column_name = mass)]
            pub weight: i64,
        },
    );
    assert!(
        generated.contains("compile_error") && generated.contains("column_name"),
        "the contribution SQL names the Rust field: {generated}"
    );
}

#[test]
fn derivation_sum_over_a_raw_identifier_field_names_the_plain_column() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c", transform = sum(r#match))] },
        &quote! { pub r#match: i64, },
    );
    assert!(
        generated.contains("\"{c}.\\\"match\\\"\""),
        "the column drops the raw-identifier prefix: {generated}"
    );
}

#[test]
fn derivation_on_a_soft_delete_child_records_it() {
    let generated = derivation_model_output(
        &quote! { #[derivation(Post, column = "c")] },
        &quote! { pub deleted_at: Option<civil::DateTime>, },
    );
    assert!(
        generated.contains("child_soft_delete : true"),
        "a soft-deleted child is counted by nobody: {generated}"
    );
}

#[test]
fn has_many_dependent_destroy_is_recorded() {
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[has_many(Comment, dependent = destroy)])];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs.len(), 1);
    assert_eq!(assocs[0].kind, AssocKind::HasMany);
    assert_eq!(assocs[0].fk, "post_id");
    assert_eq!(assocs[0].dependent, Some(DependentAction::Destroy));
}

#[test]
fn has_many_on_delete_destroy_is_recorded() {
    // The `on_delete = <action>` spelling is an accepted alias for
    // `dependent = <action>` and records the same action (#1738).
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[has_many(Comment, on_delete = destroy)])];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs.len(), 1);
    assert_eq!(assocs[0].dependent, Some(DependentAction::Destroy));
}

#[test]
fn has_many_dependent_unknown_action_is_rejected() {
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[has_many(Comment, dependent = bogus)])];
    let Err(err) = resolve_associations(&model, &attrs) else {
        panic!("expected an error");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("bogus"),
        "expected the unknown action named, got: {msg}"
    );
    assert!(
        msg.contains("destroy")
            && msg.contains("delete_all")
            && msg.contains("nullify")
            && msg.contains("restrict"),
        "expected the valid actions listed, got: {msg}"
    );
}

#[test]
fn has_one_dependent_nullify_is_recorded() {
    let model: syn::Ident = syn::parse_quote!(User);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[has_one(Profile, dependent = nullify)])];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs.len(), 1);
    assert_eq!(assocs[0].kind, AssocKind::HasOne);
    assert_eq!(assocs[0].dependent, Some(DependentAction::Nullify));
}

#[test]
fn a_model_publishes_every_model_its_delete_writes() {
    let item: TokenStream = quote! {
        #[has_many(Comment, dependent = destroy)]
        #[has_many(Like, dependent = nullify)]
        #[has_many(Audit, dependent = restrict)]
        struct Post {
            #[id]
            id: i64,
            title: String,
        }
    };
    let generated = model_macro(quote! {}, item).to_string();
    for level in 0..4 {
        assert!(
            generated.contains(&format!("const DEPENDENT_CASCADE_{level}")),
            "expected level {level}: {generated}"
        );
    }
    assert!(generated.contains("\"Comment\""), "{generated}");
    assert!(
        generated.contains("\"Like\""),
        "nullify writes the child: {generated}"
    );
    assert!(
        !generated.contains("\"Audit\""),
        "restrict only probes and writes nothing: {generated}"
    );
    assert!(
        generated.contains("PgCommentRepository :: __AUTUMN_CASCADE_0"),
        "a destroy child cascades into its own dependents: {generated}"
    );
    assert!(
        !generated.contains("PgLikeRepository :: __AUTUMN_CASCADE"),
        "nullify runs no cascade of its own: {generated}"
    );
}

#[test]
fn a_self_referencing_dependent_adds_no_cycle() {
    let item: TokenStream = quote! {
        #[has_many(Comment, dependent = destroy)]
        struct Comment {
            #[id]
            id: i64,
            body: String,
        }
    };
    let generated = model_macro(quote! {}, item).to_string();
    assert!(
        !generated.contains("DEPENDENT_CASCADE"),
        "a model that cascades only into itself publishes nothing: {generated}"
    );
}

#[test]
fn a_level_never_reads_its_own_level_of_another_type() {
    // Level k reads level k - 1 only, so a cascade that loops through two
    // models is no const cycle.
    let item: TokenStream = quote! {
        #[has_many(Comment, dependent = destroy)]
        struct Post {
            #[id]
            id: i64,
        }
    };
    let generated = model_macro(quote! {}, item).to_string();
    let level_three = generated
        .split("const DEPENDENT_CASCADE_3")
        .nth(1)
        .expect("level 3");
    assert!(level_three.contains("__AUTUMN_CASCADE_2"), "{level_three}");
    assert!(!level_three.contains("__AUTUMN_CASCADE_3"), "{level_three}");
}

#[test]
fn a_model_without_dependents_emits_no_cascade_levels() {
    let item: TokenStream = quote! {
        struct Post {
            #[id]
            id: i64,
            title: String,
        }
    };
    let generated = model_macro(quote! {}, item).to_string();
    assert!(!generated.contains("DEPENDENT_CASCADE"), "{generated}");
}

#[test]
fn model_emits_dependents_impl_for_declared_cascade() {
    // The `#[model]` expansion must generate the runtime `AutumnDependents`
    // dispatch (an inherent `dependents()` returning `RuntimeDependentSpec`s
    // resolving the child repo via the `Pg{Child}Repository` convention)
    // rather than erroring, once a `#[has_many(dependent = …)]` is declared.
    let item: TokenStream = quote! {
        #[has_many(Comment, dependent = destroy)]
        struct Post {
            #[id]
            id: i64,
            title: String,
        }
    };
    let generated = model_macro(quote! {}, item).to_string();
    assert!(
        generated.contains("fn dependents"),
        "expected an inherent dependents() fn, got: {generated}"
    );
    assert!(
        generated.contains("RuntimeDependentSpec"),
        "expected RuntimeDependentSpec entries, got: {generated}"
    );
    assert!(
        generated.contains("PgCommentRepository"),
        "expected the child repo resolved by convention, got: {generated}"
    );
    assert!(
        generated.contains("__autumn_apply_dependent_on_conn"),
        "expected the cascade thunk to call the leaf executor, got: {generated}"
    );
}

#[test]
fn belongs_to_dependent_is_rejected_as_meaningless() {
    // The child FK lives on the belongs_to side, so there is no dependent
    // to cascade — `dependent`/`on_delete` here is meaningless.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[belongs_to(User, dependent = destroy)])];
    let Err(err) = resolve_associations(&model, &attrs) else {
        panic!("expected an error");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("belongs_to"),
        "expected a belongs_to-specific rejection, got: {msg}"
    );
}

#[test]
fn has_many_without_dependent_still_parses() {
    // Regression guard: recognizing `dependent` must not disturb normal
    // `#[has_many]` parsing.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[has_many(Comment)]),
        syn::parse_quote!(#[has_many(Comment, fk = "post_id")]),
    ];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs.len(), 2);
    assert_eq!(assocs[0].fk, "post_id");
    assert_eq!(assocs[1].fk, "post_id");
}

#[test]
fn name_override_disambiguates_same_target() {
    // Two has_many to the same target, distinguished by `name =`.
    let model: syn::Ident = syn::parse_quote!(User);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[has_many(Post, fk = author_id, name = authored)]),
        syn::parse_quote!(#[has_many(Post, fk = approver_id, name = approved)]),
    ];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs.len(), 2);
    assert_eq!(assocs[0].fk, "author_id");
    assert_eq!(assocs[0].name, "authored");
    assert_eq!(assocs[1].fk, "approver_id");
    assert_eq!(assocs[1].name, "approved");
}

// ── Many-to-many (`through = join_table`) parsing (#1324) ────────────

#[test]
fn has_many_through_infers_join_columns_and_name() {
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[has_many(Tag, through = post_tags)])];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs.len(), 1);
    assert_eq!(assocs[0].kind, AssocKind::HasMany);
    // Join-table column pointing back at the source model.
    assert_eq!(assocs[0].fk, "post_id");
    assert_eq!(assocs[0].name, "tags");
    let through = assocs[0].through.as_ref().expect("through present");
    assert_eq!(through.table, "post_tags");
    // Join-table column pointing at the target model.
    assert_eq!(through.target_fk, "tag_id");
}

#[test]
fn has_many_through_accepts_fk_and_target_fk_overrides() {
    let model: syn::Ident = syn::parse_quote!(Article);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(
        #[has_many(Label, through = taggings, fk = piece_id, target_fk = sticker_id)]
    )];
    let assocs = resolve_associations(&model, &attrs).expect("parse ok");
    assert_eq!(assocs[0].fk, "piece_id");
    assert_eq!(assocs[0].name, "labels");
    let through = assocs[0].through.as_ref().expect("through present");
    assert_eq!(through.table, "taggings");
    assert_eq!(through.target_fk, "sticker_id");
}

#[test]
fn through_rejected_on_belongs_to_and_has_one() {
    let model: syn::Ident = syn::parse_quote!(Post);
    let belongs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[belongs_to(User, through = post_users)])];
    assert!(resolve_associations(&model, &belongs).is_err());
    let has_one: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[has_one(Profile, through = post_profiles)])];
    assert!(resolve_associations(&model, &has_one).is_err());
}

#[test]
fn dependent_on_through_association_is_rejected() {
    // A `through = <join_table>` association's fk names a column on the
    // join table, not on the target model, so the emitted cascade would
    // call the target repo's `__autumn_apply_dependent_on_conn` with a
    // column that does not exist there (e.g. `tags.post_id`) — deleting /
    // nullifying the wrong rows. Reject the combination directed rather
    // than silently mis-cascading (Codex P2).
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[has_many(Tag, through = post_tags, dependent = destroy)])];
    let Err(err) = resolve_associations(&model, &attrs) else {
        panic!("expected an error");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("through"),
        "expected a through-specific rejection, got: {msg}"
    );
    assert!(
        msg.contains("dependent") || msg.contains("on_delete"),
        "expected the cascade key named, got: {msg}"
    );
}

#[test]
fn on_delete_on_through_association_is_rejected() {
    // The `on_delete =` alias is rejected on a `through =` association for
    // the same reason as `dependent =` (Codex P2).
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[has_many(Tag, through = post_tags, on_delete = nullify)])];
    assert!(resolve_associations(&model, &attrs).is_err());
}

#[test]
fn target_fk_without_through_is_error() {
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[has_many(Tag, target_fk = tag_id)])];
    assert!(resolve_associations(&model, &attrs).is_err());
}

#[test]
fn m2m_colliding_mutation_method_names_rejected() {
    // The mutation-helper singular comes from the *target type*, so two
    // `through =` associations to the same target both derive an `add_tag`
    // helper — even with a distinct `name = ...` (which only renames the
    // accessor/trait, not the target-derived `add_`/`remove_`). Reject at
    // macro time rather than emitting a trait with duplicate methods.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[has_many(Tag, through = post_tags)]),
        syn::parse_quote!(#[has_many(Tag, through = featured_post_tags, name = featured_tags)]),
    ];
    assert!(resolve_associations(&model, &attrs).is_err());
}

#[test]
fn m2m_helper_override_re_enables_two_relations_to_same_target() {
    // #1785 escape hatch: two m2m associations to the *same* target type
    // (`User`, both through `friendships`) compile when each carries a
    // distinct `helper = "..."` override, because the collision check keys
    // on the *resolved* singular (the override) instead of the
    // target-derived one.
    let model: syn::Ident = syn::parse_quote!(User);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(
            #[has_many(User, through = friendships, name = followers,
                       fk = followed_id, target_fk = follower_id,
                       helper = follower)]
        ),
        syn::parse_quote!(
            #[has_many(User, through = friendships, name = following,
                       fk = follower_id, target_fk = followed_id,
                       helper = following)]
        ),
    ];
    assert!(
        resolve_associations(&model, &attrs).is_ok(),
        "distinct `helper = ...` overrides must re-enable dual m2m to one target"
    );
}

#[test]
fn m2m_helper_override_matching_derived_still_collides() {
    // A `helper` override that resolves to the same singular as another
    // association's target-derived singular still collides — the check
    // keys on the resolved name, override or not.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[has_many(Tag, through = post_tags)]),
        syn::parse_quote!(
            #[has_many(Label, through = post_labels, name = labels, helper = tag)]
        ),
    ];
    assert!(
        resolve_associations(&model, &attrs).is_err(),
        "an override colliding with a derived singular must still be rejected"
    );
}

#[test]
fn m2m_helper_override_requires_through() {
    // `helper = ...` only affects m2m mutation helpers, so it is rejected
    // on a non-`through` association rather than silently ignored.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[has_many(Comment, helper = commentary)])];
    assert!(resolve_associations(&model, &attrs).is_err());
}

#[test]
fn model_macro_m2m_helper_override_generates_distinct_helpers() {
    // End-to-end #1785: the followers/following-through-`Friendship`
    // pattern generates distinct `add_follower`/`add_following` (and
    // `remove_`) helpers keyed on the `helper = ...` override, not the
    // colliding target-derived `add_user`.
    let generated = model_macro(
        quote! {},
        quote! {
            #[has_many(User, through = friendships, name = followers,
                       fk = followed_id, target_fk = follower_id,
                       helper = follower)]
            #[has_many(User, through = friendships, name = following,
                       fk = follower_id, target_fk = followed_id,
                       helper = following)]
            pub struct User {
                #[id]
                pub id: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("add_follower"),
        "expected add_follower helper, got: {generated}"
    );
    assert!(
        generated.contains("remove_follower"),
        "expected remove_follower helper"
    );
    assert!(
        generated.contains("add_following"),
        "expected add_following helper"
    );
    assert!(
        generated.contains("remove_following"),
        "expected remove_following helper"
    );
    assert!(
        !generated.contains("add_user"),
        "must not fall back to the colliding target-derived add_user"
    );
    assert!(
        generated.contains("set_followers") && generated.contains("set_following"),
        "the set_ (replace-all) helpers keep their per-association accessor names"
    );
}

#[test]
fn m2m_mutation_singular_derives_from_target_type() {
    // #1753 regression (Codex): the m2m mutation-helper singular must come
    // from the *target type* (`pascal_to_snake`), not by stripping a
    // trailing `s` from the smart-pluralized accessor name. Otherwise
    // irregular plurals produce broken helpers: `categories` → `categorie`
    // (should be `category`), `people` → `people` (should be `person`).
    let category: syn::Ident = syn::parse_quote!(Category); // -ies class
    let person: syn::Ident = syn::parse_quote!(Person); // irregular class
    let comment: syn::Ident = syn::parse_quote!(Comment); // plain class
    assert_eq!(m2m_mutation_singular(&category), "category");
    assert_eq!(m2m_mutation_singular(&person), "person");
    assert_eq!(m2m_mutation_singular(&comment), "comment");
}

#[test]
fn model_macro_m2m_mutation_helper_singular_uses_target_for_irregular_plurals() {
    // End-to-end #1753 guard: a `through =` association to an
    // irregular-plural target keeps the smart-pluralized accessor/`set_`
    // name (`categories`) while the `add_`/`remove_` helpers use the
    // target type's singular (`category`), never the broken de-pluralized
    // accessor (`categorie`).
    let generated = model_macro(
        quote! {},
        quote! {
            #[has_many(Category, through = post_categories)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("add_category"),
        "expected add_category helper, got: {generated}"
    );
    assert!(
        generated.contains("remove_category"),
        "expected remove_category helper"
    );
    assert!(
        !generated.contains("add_categorie"),
        "must not emit the broken de-pluralized `add_categorie`"
    );
    assert!(
        generated.contains("set_categories"),
        "the set_ (replace-all) helper keeps the smart plural accessor name"
    );
}

#[test]
fn model_macro_m2m_mutation_helper_singular_uses_target_for_irregular_person() {
    // `Person` → accessor `people`; the `add_`/`remove_` helpers must use
    // the target singular `person`, not the (unchanged-by-strip-`s`)
    // `people`.
    let generated = model_macro(
        quote! {},
        quote! {
            #[has_many(Person, through = team_people)]
            pub struct Team {
                #[id]
                pub id: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("add_person"),
        "expected add_person helper, got: {generated}"
    );
    assert!(
        generated.contains("remove_person"),
        "expected remove_person helper"
    );
    assert!(
        !generated.contains("add_people"),
        "must not emit the broken `add_people`"
    );
}

// ── Many-to-many codegen shape (#1324) ────────────────────────────────

#[test]
fn model_macro_m2m_emits_hidden_join_table_module() {
    let generated = model_macro(
        quote! {},
        quote! {
            #[has_many(Tag, through = post_tags)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("__autumn_m2m_post_tags") || generated.contains("__autumn_m2m"),
        "expected a hidden m2m join-table module, got: {generated}"
    );
    assert!(
        generated.contains("table !"),
        "expected a diesel table! invocation"
    );
    assert!(
        generated.contains("allow_tables_to_appear_in_same_query"),
        "expected the join table to be allowed alongside the target table"
    );
}

#[test]
fn model_macro_m2m_loader_uses_single_inner_join_and_keep() {
    let generated = model_macro(
        quote! {},
        quote! {
            #[has_many(Tag, through = post_tags)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("inner_join"),
        "expected a single inner_join loader"
    );
    assert!(
        generated.contains("eq_any"),
        "expected a batched WHERE ... IN filter"
    );
    assert!(
        generated.contains("__autumn_preload_keep"),
        "expected the m2m loader to scope rows with the per-row keep predicate"
    );
}

#[test]
fn model_macro_m2m_emits_mutation_trait() {
    let generated = model_macro(
        quote! {},
        quote! {
            #[has_many(Tag, through = post_tags)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("PostTagsMutations"),
        "expected a per-association mutation trait"
    );
    assert!(
        generated.contains("add_tag"),
        "expected an add_tag mutation helper"
    );
    assert!(
        generated.contains("remove_tag"),
        "expected a remove_tag mutation helper"
    );
    assert!(
        generated.contains("set_tags"),
        "expected a set_tags (replace-all) mutation helper"
    );
    assert!(
        generated.contains("on_conflict_do_nothing") || generated.contains("on_conflict"),
        "expected add_tag to be idempotent via ON CONFLICT DO NOTHING"
    );
    assert!(
        generated.contains("M2mConnSource"),
        "expected the mutation trait to be blanket-implemented over M2mConnSource"
    );
}

#[test]
fn model_macro_m2m_set_locks_the_links_and_writes_only_the_difference() {
    let generated = model_macro(
        quote! {},
        quote! {
            #[has_many(Tag, through = post_tags)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    )
    .to_string();
    let set = &generated[generated.rfind("async fn set_tags").expect("set_tags")..];
    let at = |needle: &str| {
        set.find(needle)
            .unwrap_or_else(|| panic!("no `{needle}`: {set}"))
    };
    // It reads before it writes, as the other read-modify-write paths do.
    assert!(at("scoped_immediate_transaction") < at("maybe_for_update"));
    assert!(at("maybe_for_update") < at("diesel :: delete"));
    // The delete names the stale links instead of taking all of them.
    assert!(at("diesel :: delete") < at("eq_any (__stale)"));
    assert!(at("eq_any (__stale)") < at("insert_into"));
}

#[test]
fn model_macro_m2m_mutations_refuse_a_ledgered_join_table() {
    // #2319: the link writes record no ledger revision.
    let generated = model_macro(
        quote! {},
        quote! {
            #[has_many(Tag, through = post_tags)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    )
    .to_string();
    let guard = "refuse_out_of_band_write (\"post_tags\" , \"has_many through\")";
    assert_eq!(
        generated.matches(guard).count(),
        3,
        "add, remove and set must each refuse: {generated}"
    );
}

#[test]
fn model_macro_factory_refuses_before_it_creates_associations() {
    // #2319: a refused factory call must write nothing, so the guard runs
    // before any `#[factory_assoc]` parent is created.
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
                #[factory_assoc(User)]
                pub user_id: i64,
            }
        },
    )
    .to_string();
    let guard = generated
        .find("refuse_out_of_band_write (\"posts\" , \"factory\")")
        .expect("the factory refuses a ledgered table");
    let assoc = generated
        .find("User :: factory () . create (pool)")
        .expect("the factory creates the association");
    assert!(guard < assoc, "{generated}");
}

#[test]
fn model_macro_votable_refuses_a_ledgered_target_and_edge_table() {
    // #2319: the aggregate UPDATE and the edge writes record no revision.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
                pub score: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("refuse_out_of_band_write (\"posts\" , \"votable aggregate\")"),
        "{generated}"
    );
    assert!(
        generated.contains("refuse_out_of_band_write (\"votes\" , \"votable edge\")"),
        "{generated}"
    );
}

// ── Votable (#1362) parsing ───────────────────────────────────────────
//
// `#[votable(by = <Reactor>, ...)]` declares a reaction edge table plus an
// aggregate column maintained on the model. Every key except `by` is
// optional and inferred from conventions, so the defaults are the part
// most worth pinning down: they are what makes the attribute a one-liner
// on a conventionally-named schema.

#[test]
fn votable_defaults_map_onto_conventional_columns() {
    // The canonical declaration on a conventionally-named schema: every
    // column name is inferred, and the inference must land exactly on
    // `votes(user_id, post_id, value)` + `posts.score`.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[votable(by = User, aggregate = sum)])];
    let spec = resolve_votable(&model, &attrs)
        .expect("parse ok")
        .expect("a #[votable] spec");
    assert_eq!(spec.reactor.to_string(), "User");
    assert_eq!(spec.aggregate, VoteAggregate::Sum);
    assert_eq!(spec.name, "vote");
    assert_eq!(spec.table, "votes");
    assert_eq!(spec.reactor_fk, "user_id");
    assert_eq!(spec.target_fk, "post_id");
    assert_eq!(spec.value_column.as_deref(), Some("value"));
    assert_eq!(spec.column, "score");
}

#[test]
fn votable_defaults_to_sum_when_aggregate_is_omitted() {
    // The attribute is *votable* — a vote is signed, so `sum` is the
    // default and `count` is the opt-in.
    let model: syn::Ident = syn::parse_quote!(Post);
    let bare: Vec<syn::Attribute> = vec![syn::parse_quote!(#[votable(by = User)])];
    let explicit: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[votable(by = User, aggregate = sum)])];
    let bare = resolve_votable(&model, &bare)
        .expect("parse ok")
        .expect("a #[votable] spec");
    let explicit = resolve_votable(&model, &explicit)
        .expect("parse ok")
        .expect("a #[votable] spec");
    assert_eq!(bare.aggregate, VoteAggregate::Sum);
    assert_eq!(bare.aggregate, explicit.aggregate);
    assert_eq!(bare.table, explicit.table);
    assert_eq!(bare.column, explicit.column);
    assert_eq!(bare.value_column, explicit.value_column);
}

#[test]
fn votable_count_mode_infers_name_count_column() {
    // `aggregate = count` is unary membership: the aggregate column is
    // `{name}_count` and the edge table has no value column at all (its
    // rows are pure membership, like an m2m join row).
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[votable(by = User, aggregate = count)])];
    let spec = resolve_votable(&model, &attrs)
        .expect("parse ok")
        .expect("a #[votable] spec");
    assert_eq!(spec.aggregate, VoteAggregate::Count);
    assert_eq!(spec.name, "vote");
    assert_eq!(spec.table, "votes");
    assert_eq!(spec.column, "vote_count");
    assert_eq!(
        spec.value_column, None,
        "a count-mode edge table stores no value column"
    );
}

#[test]
fn votable_name_override_drives_table_and_column() {
    // `name` is the single knob a likes feature needs: it drives both the
    // pluralized table name and the `{name}_count` aggregate column, so
    // `name = like` yields `likes` / `like_count` with no other overrides.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[votable(by = User, aggregate = count, name = like)])];
    let spec = resolve_votable(&model, &attrs)
        .expect("parse ok")
        .expect("a #[votable] spec");
    assert_eq!(spec.name, "like");
    assert_eq!(spec.table, "likes");
    assert_eq!(spec.column, "like_count");
    assert_eq!(spec.reactor_fk, "user_id");
    assert_eq!(spec.target_fk, "post_id");
}

#[test]
fn votable_explicit_overrides_win() {
    // Every inferred name has an override for schemas that do not follow
    // the convention; none of the defaults may leak through.
    let model: syn::Ident = syn::parse_quote!(Article);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(
        #[votable(by = Member, aggregate = sum, name = rating, table = ratings,
                  reactor_fk = member_id, target_fk = piece_id,
                  value_column = weight, column = rating_total)]
    )];
    let spec = resolve_votable(&model, &attrs)
        .expect("parse ok")
        .expect("a #[votable] spec");
    assert_eq!(spec.reactor.to_string(), "Member");
    assert_eq!(spec.aggregate, VoteAggregate::Sum);
    assert_eq!(spec.name, "rating");
    assert_eq!(spec.table, "ratings");
    assert_eq!(spec.reactor_fk, "member_id");
    assert_eq!(spec.target_fk, "piece_id");
    assert_eq!(spec.value_column.as_deref(), Some("weight"));
    assert_eq!(spec.column, "rating_total");
}

#[test]
fn votable_accepts_string_literal_values() {
    // Like the association attributes, each value may be spelled as a bare
    // ident or as a string literal — the two must resolve identically.
    let model: syn::Ident = syn::parse_quote!(Post);
    let idents: Vec<syn::Attribute> = vec![syn::parse_quote!(
        #[votable(by = User, name = vote, table = votes, reactor_fk = user_id,
                  target_fk = post_id, value_column = value, column = score)]
    )];
    let literals: Vec<syn::Attribute> = vec![syn::parse_quote!(
        #[votable(by = User, name = "vote", table = "votes", reactor_fk = "user_id",
                  target_fk = "post_id", value_column = "value", column = "score")]
    )];
    let idents = resolve_votable(&model, &idents)
        .expect("bare idents parse ok")
        .expect("a #[votable] spec");
    let literals = resolve_votable(&model, &literals)
        .expect("string literals parse ok")
        .expect("a #[votable] spec");
    assert_eq!(idents.name, literals.name);
    assert_eq!(idents.table, literals.table);
    assert_eq!(idents.reactor_fk, literals.reactor_fk);
    assert_eq!(idents.target_fk, literals.target_fk);
    assert_eq!(idents.value_column, literals.value_column);
    assert_eq!(idents.column, literals.column);
}

#[test]
fn votable_requires_by() {
    // There is no positional head: the reactor model is always named, so a
    // `#[votable]` with no `by =` must say exactly what to add.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[votable(aggregate = sum)])];
    let Err(err) = resolve_votable(&model, &attrs) else {
        panic!("expected an error");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("requires `by = <ReactorModel>`"),
        "expected the missing-`by` error to name the key, got: {msg}"
    );
}

#[test]
fn votable_rejects_unknown_key() {
    // A typo'd key must enumerate the accepted vocabulary rather than
    // being silently ignored.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[votable(by = User, aggregat = sum)])];
    let Err(err) = resolve_votable(&model, &attrs) else {
        panic!("expected an error");
    };
    let msg = err.to_string();
    for key in [
        "by",
        "aggregate",
        "name",
        "table",
        "reactor_fk",
        "target_fk",
        "value_column",
        "column",
    ] {
        assert!(
            msg.contains(key),
            "expected the unknown-key error to enumerate `{key}`, got: {msg}"
        );
    }
    assert!(
        msg.contains("votable"),
        "expected the unknown-key error to name the attribute, got: {msg}"
    );
}

#[test]
fn votable_rejects_unknown_aggregate() {
    // Only the two supported modes exist; `avg`/`star` style ratings are
    // explicitly out of scope for #1362 and must not resolve to a default.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[votable(by = User, aggregate = avg)])];
    let Err(err) = resolve_votable(&model, &attrs) else {
        panic!("expected an error");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("unknown aggregate `avg`"),
        "expected the offending aggregate quoted back, got: {msg}"
    );
    assert!(
        msg.contains("sum") && msg.contains("count"),
        "expected both supported modes named, got: {msg}"
    );
}

#[test]
fn votable_rejects_value_column_in_count_mode() {
    // A count-mode edge table has no value column, so `value_column = ...`
    // is a category error rather than a harmless extra key.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(
        #[votable(by = User, aggregate = count, value_column = value)]
    )];
    let Err(err) = resolve_votable(&model, &attrs) else {
        panic!("expected an error");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("value_column"),
        "expected the offending key named, got: {msg}"
    );
    assert!(
        msg.contains("aggregate = count"),
        "expected the conflicting mode named, got: {msg}"
    );
    assert!(
        msg.contains("aggregate = sum"),
        "expected the fix (switch to sum, or drop the key) spelled out, got: {msg}"
    );
}

#[test]
fn votable_rejects_duplicate_attribute() {
    // At most one `#[votable]` per model: the emitted trait is
    // `{Model}Reactions` with `react`/`reaction_of`, so a second
    // declaration would generate colliding methods.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[votable(by = User, aggregate = sum)]),
        syn::parse_quote!(#[votable(by = User, aggregate = count, name = like)]),
    ];
    let Err(err) = resolve_votable(&model, &attrs) else {
        panic!("expected an error");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("at most one `#[votable]` per model"),
        "expected the one-per-model rule stated, got: {msg}"
    );
}

#[test]
fn votable_rejects_composite_primary_keys() {
    // PR #2177 review (P1): with two `#[id]` fields the pk resolution
    // would silently take the first component — S1 could lock, and S5
    // update, every row sharing it, and distinct targets would collapse
    // onto one edge key. A composite-keyed model must be a directed
    // compile error, not a wrong-row runtime hazard.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Enrollment {
                #[id]
                pub course_id: i64,
                #[id]
                pub student_id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error"),
        "expected a compile error for a composite-keyed votable model, \
             got: {generated}"
    );
    assert!(
        generated.contains("requires a single `i64` primary key")
            && generated.contains("`course_id`, `student_id`"),
        "expected the directed composite-key message naming both key \
             components, got: {generated}"
    );
}

#[test]
fn votable_rejects_non_identifier_string_values() {
    // Every name-shaped value is spliced into a generated ident through
    // `format_ident!`, which *panics* on a non-identifier — an opaque
    // "proc macro panicked" with no span. Each key must instead produce a
    // directed error naming the offending value.
    let model: syn::Ident = syn::parse_quote!(Post);
    for (key, attr) in [
        (
            "table",
            syn::parse_quote!(#[votable(by = User, table = "my votes")]),
        ),
        (
            "name",
            syn::parse_quote!(#[votable(by = User, name = "my vote")]),
        ),
        (
            "reactor_fk",
            syn::parse_quote!(#[votable(by = User, reactor_fk = "user id")]),
        ),
        (
            "target_fk",
            syn::parse_quote!(#[votable(by = User, target_fk = "post-id")]),
        ),
        (
            "value_column",
            syn::parse_quote!(#[votable(by = User, value_column = "1value")]),
        ),
        (
            "column",
            syn::parse_quote!(#[votable(by = User, column = "score; DROP TABLE posts")]),
        ),
        ("by", syn::parse_quote!(#[votable(by = "Not A Type")])),
    ] {
        let attrs: Vec<syn::Attribute> = vec![attr];
        let Err(err) = resolve_votable(&model, &attrs) else {
            panic!("expected `{key}` with a non-identifier value to be rejected");
        };
        let msg = err.to_string();
        assert!(
            msg.contains("is not a valid identifier") || msg.contains("valid model type name"),
            "expected a directed identifier error for `{key}`, got: {msg}"
        );
        assert!(
            msg.contains(key),
            "expected the error to name the offending key `{key}`, got: {msg}"
        );
    }
}

#[test]
fn votable_rejects_raw_identifier_values() {
    // A raw identifier parses as an `Ident` but renders its `r#` prefix
    // into the generated table/column/module names, silently producing a
    // column that cannot exist. Reject it with the same directed error
    // rather than emitting garbage.
    let model: syn::Ident = syn::parse_quote!(Post);
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[votable(by = User, name = r#type)])];
    let Err(err) = resolve_votable(&model, &attrs) else {
        panic!("expected a raw-identifier `name` to be rejected");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("is not a valid identifier"),
        "expected the identifier error, got: {msg}"
    );
    assert!(
        msg.contains("r#"),
        "expected the error to mention the `r#` prefix, got: {msg}"
    );
}

#[test]
fn votable_rejects_duplicate_key_within_one_attribute() {
    // A repeated key silently last-writes today, so `by = User, by = Bot`
    // would compile against the wrong reactor. Reject it, quoting both
    // values so the mistake is obvious.
    let model: syn::Ident = syn::parse_quote!(Post);

    let by: Vec<syn::Attribute> = vec![syn::parse_quote!(#[votable(by = User, by = Bot)])];
    let Err(err) = resolve_votable(&model, &by) else {
        panic!("expected a duplicate `by` to be rejected");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("duplicate `by = ...`"),
        "expected the duplicate-key error to name the key, got: {msg}"
    );
    assert!(
        msg.contains("User") && msg.contains("Bot"),
        "expected both the previous and the new value quoted back, got: {msg}"
    );

    let aggregate: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[votable(by = User, aggregate = sum, aggregate = count)])];
    let Err(err) = resolve_votable(&model, &aggregate) else {
        panic!("expected a duplicate `aggregate` to be rejected");
    };
    let msg = err.to_string();
    assert!(
        msg.contains("duplicate `aggregate = ...`"),
        "expected the duplicate-key error to name the key, got: {msg}"
    );
    assert!(
        msg.contains("sum") && msg.contains("count"),
        "expected both the previous and the new value quoted back, got: {msg}"
    );
}

#[test]
fn votable_aggregate_column_must_exist_on_model() {
    // The hidden edge module declares the aggregate column regardless, so
    // a missing field would otherwise only surface as a runtime `42703` on
    // the first vote. Mirror the `shard_key` field-existence check.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("compile_error"),
        "expected a compile error for the missing aggregate column, got: {generated}"
    );
    assert!(
        generated.contains("votable aggregate column `score` not found on model `Post`"),
        "expected the directed missing-column message, got: {generated}"
    );
    assert!(
        generated.contains("column = "),
        "expected the error to point at the `column = <field>` override, got: {generated}"
    );
}

#[test]
fn votable_aggregate_column_must_be_i64() {
    // The aggregate is `SUM(value)` / `COUNT(*)` — BIGINT — projected as
    // `Int8` in the hidden module and written back as an `i64`. An `i32` or
    // `Option<i64>` field would otherwise fail as an opaque Diesel
    // trait-resolution wall inside the generated `react()`.
    for (ty, rendered) in [
        (quote! { i32 }, "i32"),
        (quote! { Option<i64> }, "Option < i64 >"),
    ] {
        let generated = model_macro(
            quote! {},
            quote! {
                #[votable(by = User, aggregate = sum)]
                pub struct Post {
                    #[id]
                    pub id: i64,
                    pub score: #ty,
                }
            },
        )
        .to_string();

        assert!(
            generated.contains("compile_error"),
            "expected a compile error for a `{rendered}` aggregate column, got: {generated}"
        );
        assert!(
            generated.contains("votable aggregate column `score` on model `Post` must be `i64`"),
            "expected the directed wrong-type message, got: {generated}"
        );
        assert!(
            generated.contains(&format!("found `{rendered}`")),
            "expected the offending type quoted back, got: {generated}"
        );
    }
}

#[test]
fn votable_aggregate_accepts_equivalent_i64_spellings_via_typed_guard() {
    // PR #2177 review: the macro-level check must only reject spellings
    // that are *definitely* wrong. `std::primitive::i64` (or an alias) IS
    // `i64`; token-text equality would reject it. Such spellings pass the
    // macro and are enforced by the emitted `const` guard instead — which
    // must also be present in the plain-`i64` case as the backstop for
    // wrong aliases.
    for ty in [quote! { std::primitive::i64 }, quote! { i64 }] {
        let generated = model_macro(
            quote! {},
            quote! {
                #[votable(by = User, aggregate = sum)]
                pub struct Post {
                    #[id]
                    pub id: i64,
                    pub score: #ty,
                }
            },
        )
        .to_string();

        assert!(
            !generated.contains("compile_error"),
            "an i64-equivalent spelling must not be rejected, got: {generated}"
        );
        assert!(
            generated.contains("__autumn_votable_model . score"),
            "expected the aggregate-field type guard to be emitted, got: {generated}"
        );
    }
}

// ── Votable (#1362) codegen shape ─────────────────────────────────────
//
// These assert on the *shape* of the emitted token stream (substrings of
// `TokenStream::to_string()`, which space-separates tokens). Behaviour is
// covered by the Docker-gated integration tests; what matters here is that
// the race-safety primitives (immediate transaction, pg-only `FOR UPDATE`,
// explicit `ON CONFLICT` arbiter) are actually present in the codegen.

#[test]
fn votable_emits_hidden_edge_table_module() {
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("mod __autumn_votable_4_post_vote"),
        "expected a length-prefixed hidden edge-table module, got: {generated}"
    );
    assert!(
        generated.contains("votes (user_id , post_id)"),
        "expected the edge table keyed on the composite (reactor, target) \
             pair — the load-bearing ON CONFLICT arbiter, got: {generated}"
    );
    assert!(
        generated.contains("user_id -> Int8") && generated.contains("post_id -> Int8"),
        "expected non-nullable Int8 fk columns (a NULL target would defeat \
             the unique arbiter), got: {generated}"
    );
    assert!(
        generated.contains("value -> Int2"),
        "expected the sum-mode value column typed SMALLINT, got: {generated}"
    );
}

#[test]
fn votable_emits_target_projection_in_the_hidden_module() {
    // Deliberately self-contained: the target table is projected inside the
    // hidden module (id + aggregate [+ deleted_at]) rather than referencing
    // the app's `crate::schema::*`, so the codegen cannot pick up a
    // conflicting column type and needs no schema module in scope.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("posts (id)"),
        "expected a minimal target-table projection, got: {generated}"
    );
    assert!(
        generated.contains("score -> Int8"),
        "expected the aggregate column projected as BIGINT, got: {generated}"
    );
}

#[test]
fn votable_target_projection_keys_on_the_models_real_primary_key() {
    // PR #2177 review (P1): a model whose `#[id]` field is not named `id`
    // (e.g. `memo_id`) has no `id` column at all — or worse, an unrelated
    // one. The hidden projection, the S1 lock, and the S5 aggregate UPDATE
    // must all key on the resolved primary-key column, never a hard-coded
    // `id`.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Memo {
                #[id]
                pub memo_id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("memos (memo_id)"),
        "expected the target projection keyed on the model's real primary \
             key, got: {generated}"
    );
    assert!(
        !generated.contains("memos (id)"),
        "no hard-coded `id` primary key may survive on the target \
             projection, got: {generated}"
    );
    assert!(
        generated
            .matches("memos :: memo_id . eq (target_id)")
            .count()
            >= 3,
        "S1 (both backend arms) and S5 must filter the target table on the \
             resolved primary key, got: {generated}"
    );
}

#[test]
fn votable_target_projection_honors_diesel_renamed_primary_key() {
    // #2662: a `#[diesel(column_name)]` on the `#[id]` field renames the
    // physical column; the hidden projection and the S1/S5 filters must
    // name it, not the Rust field — otherwise the lock and the aggregate
    // UPDATE hit a column that does not exist.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                #[diesel(column_name = "post_uuid")]
                pub uuid: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("posts (post_uuid)"),
        "expected the target projection keyed on the physical primary \
             key, got: {generated}"
    );
    assert!(
        !generated.contains("posts (uuid)"),
        "the Rust field name must not survive as the projection key, got: \
             {generated}"
    );
    assert!(
        generated
            .matches("posts :: post_uuid . eq (target_id)")
            .count()
            >= 3,
        "S1 (both backend arms) and S5 must filter the target table on \
             the physical primary key, got: {generated}"
    );
}

#[test]
fn votable_target_projection_keeps_a_raw_keyword_primary_key_raw() {
    // A keyword `#[id]` field (`r#type`) unraws to `type` for SQL; the
    // hidden `diesel::table!` and its paths must splice it back as the raw
    // identifier, or the projection does not parse.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub r#type: i64,
                pub score: i64,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("posts (r#type)"),
        "the projection key must stay a raw identifier, got: {generated}"
    );
    assert!(
        generated.contains("posts :: r#type . eq (target_id)"),
        "the S1/S5 filters must use the raw identifier, got: {generated}"
    );
}

#[test]
fn votable_emits_reactions_trait_and_blanket_impl() {
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("trait PostReactions"),
        "expected a per-model reactions trait, got: {generated}"
    );
    assert!(
        generated.contains("fn react"),
        "expected the react() helper, got: {generated}"
    );
    assert!(
        generated.contains("fn reaction_of"),
        "expected the reaction_of() accessor, got: {generated}"
    );
    assert!(
        generated.contains("M2mConnSource < Model = Post >"),
        "expected the trait blanket-implemented over the repository's \
             connection source, got: {generated}"
    );
}

#[test]
fn votable_react_runs_in_an_immediate_transaction() {
    // The edge mutation and the aggregate recompute must commit together,
    // and the SQLite arm needs `BEGIN IMMEDIATE` (single writer) rather
    // than a deferred snapshot that upgrades mid-transaction.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("scoped_immediate_transaction"),
        "expected react() to wrap its statements in the write-path \
             transaction primitive, got: {generated}"
    );
}

#[test]
fn votable_react_locks_the_target_row_on_pg_only() {
    // A locking clause is a parse error on SQLite, so the row lock lives in
    // the `pg` arm of `backend_select!` — the unselected arm is never
    // type-checked — and SQLite gets its mutual exclusion from BEGIN
    // IMMEDIATE. `FOR NO KEY UPDATE`, not `FOR UPDATE`: `react()` writes only
    // a non-key column, and the weaker mode still self-conflicts, keeping
    // reactions on one target serialized, without conflicting with the `FOR
    // KEY SHARE` locks Postgres takes for foreign-key checks, so a concurrent
    // `INSERT INTO comments (post_id) …` does not queue behind a vote.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("backend_select"),
        "expected the per-backend split, got: {generated}"
    );
    // The lock must be part of the S1 locking SELECT itself (same statement
    // as the existence/soft-delete guard), not merely present somewhere.
    assert!(
        generated.contains(
            "pg => { __autumn_votable_4_post_vote :: posts :: table . filter \
                 (__autumn_votable_4_post_vote :: posts :: id . eq (target_id)) . select \
                 (__autumn_votable_4_post_vote :: posts :: id) . for_no_key_update ()"
        ),
        "expected FOR NO KEY UPDATE chained onto the pg arm's S1 target \
             select, got: {generated}"
    );
    // …and it must live *only* there: the sqlite arm cannot even parse it.
    let s1 = generated
        .split_once("let __target")
        .expect("the S1 locking select")
        .1;
    let pg_arm = s1
        .split_once("sqlite =>")
        .expect("the backend_select! sqlite arm")
        .0;
    assert!(
        pg_arm.contains(". for_no_key_update ()"),
        "expected the row lock inside the pg arm, got: {pg_arm}"
    );
    assert_eq!(
        generated.matches("for_no_key_update").count(),
        1,
        "expected exactly one locking clause (pg arm only), got: {generated}"
    );
}

#[test]
fn votable_react_upserts_with_an_explicit_arbiter() {
    // An `ON CONFLICT DO UPDATE` with no arbiter is a syntax error, and the
    // wrong column list raises 42P10 on a table carrying more than one
    // unique constraint (reddit-clone's `votes` has two).
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    // The full arbiter column list, not just "an on_conflict somewhere": a
    // regression to a single-column arbiter (`(user_id)`) is exactly the
    // 42P10 this pins, and would still satisfy a bare `contains`.
    assert!(
        generated.contains(
            "on_conflict ((__autumn_votable_4_post_vote :: votes :: user_id , \
                 __autumn_votable_4_post_vote :: votes :: post_id ,))"
        ),
        "expected the composite (reactor_fk, target_fk) ON CONFLICT \
             arbiter, got: {generated}"
    );
    assert!(
        generated.contains("do_update"),
        "expected ON CONFLICT DO UPDATE (not DO NOTHING), got: {generated}"
    );
    assert!(
        generated.contains("excluded"),
        "expected the conflicting row to take EXCLUDED.value, got: {generated}"
    );
}

#[test]
fn votable_count_mode_react_has_no_value_parameter() {
    // A count reaction is unary membership, so `react()` drops the `value`
    // argument entirely rather than taking an ignored one.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = count)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub vote_count: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("trait PostReactions") && generated.contains("fn react"),
        "expected the reactions trait in count mode too, got: {generated}"
    );
    assert!(
        !generated.contains("value : i16"),
        "count-mode react() must not take a value parameter, got: {generated}"
    );
    assert!(
        !generated.contains("-> Int2"),
        "a count-mode edge table has no value column, got: {generated}"
    );
}

#[test]
fn votable_soft_delete_target_gates_the_lock_and_the_update() {
    // AC6: when the model has a `deleted_at` field, both the locking SELECT
    // and the aggregate UPDATE carry `deleted_at IS NULL`, so a
    // soft-deleted target is NotFound and its aggregate is untouched. A
    // model without the field pays nothing.
    let soft = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
                pub deleted_at: Option<civil::DateTime>,
            }
        },
    )
    .to_string();
    let hard = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    // Three sites, all load-bearing: the pg arm's locking S1 select, the
    // sqlite arm's S1 select, and the S5 aggregate UPDATE. Dropping any one
    // of them lets a soft-deleted target be reacted on (or its aggregate
    // rewritten), so count them rather than accepting a single hit.
    assert!(
        soft.matches("deleted_at . is_null ()").count() >= 3,
        "expected the soft-delete guard on both S1 arms and the S5 update \
             (>= 3 sites), got {}: {soft}",
        soft.matches("deleted_at . is_null ()").count()
    );
    assert!(
        soft.contains("deleted_at -> Nullable < Timestamp >"),
        "expected deleted_at projected into the hidden target table, got: {soft}"
    );
    assert!(
        !hard.contains("is_null"),
        "a model without deleted_at must not emit a soft-delete guard, got: {hard}"
    );
}

/// The hidden `__autumn_votable_*` module and everything the `#[votable]`
/// declaration emits after it. Scoping the tenant assertions to this slice
/// keeps them from matching the *rest* of `#[model]`'s codegen, which
/// legitimately mentions `tenant_id` for a model that has the column
/// (`HasTenantIdColumn`, the insertable selector, …).
fn votable_slice(generated: &str) -> &str {
    let start = generated
        .find("mod __autumn_votable_")
        .expect("the votable codegen starts at its hidden module");
    &generated[start..]
}

#[test]
fn votable_tenant_scoped_target_is_filtered_in_s1_s5_and_reaction_of() {
    // PR #2177 review (P1): through a `#[repository(..., tenant_scoped)]`
    // repository, filtering the target by primary key alone lets a caller
    // react to ANOTHER tenant's row — an edge insert plus an aggregate
    // UPDATE across the tenant boundary. When the model carries a
    // `tenant_id` column the codegen must project it and emit a
    // tenant-filtered arm everywhere the target is touched.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub tenant_id: String,
                pub score: i64,
            }
        },
    )
    .to_string();
    let votable = votable_slice(&generated);

    assert!(
        votable.contains("tenant_id -> Text"),
        "expected tenant_id projected into the hidden target table, got: {votable}"
    );
    assert!(
        votable.contains("self . __autumn_m2m_tenant_scope ()"),
        "expected the tenant predicate resolved through the repository's \
             M2mConnSource, not read from the task-local directly, got: {votable}"
    );

    // Exactly four tenant-filtered sites, each load-bearing and each the scoped
    // half of a two-arm match; the other arm is the unfiltered query, taken for a
    // non-`tenant_scoped` repository or `across_tenants()`:
    //
    //   1. S1, `pg` arm     — the locking existence guard,
    //   2. S1, `sqlite` arm — the same guard without the row lock,
    //   3. S5               — the aggregate UPDATE,
    //   4. `reaction_of`    — the tenant EXISTS folded into the edge lookup.
    //
    // The arms stay separate whole queries rather than one boxed query with a
    // conditional predicate, because S1's `pg` arm carries `.for_no_key_update()`.
    // Pinned exactly: a fifth would mean a duplicated statement, and a third that
    // some path lost its filter and can write across the tenant boundary again.
    assert_eq!(
        votable.matches("tenant_id . eq").count(),
        4,
        "expected exactly 4 tenant-filtered target sites (S1 pg, S1 sqlite, \
             S5, reaction_of's EXISTS), got: {votable}"
    );
    // reaction_of's tenant boundary must be a single-snapshot predicate —
    // an EXISTS on the target inside the edge lookup itself — never a
    // separate probe statement, which under READ COMMITTED is a TOCTOU
    // window: a concurrent tenant reassignment lands between probe and
    // lookup and the foreign edge leaks anyway (PR #2177 review).
    assert!(
        votable.contains(":: dsl :: exists"),
        "reaction_of's tenant check must be an EXISTS folded into the edge \
             lookup, got: {votable}"
    );
    assert!(
        !votable.contains("__in_tenant"),
        "the two-statement tenant probe must not survive, got: {votable}"
    );
    assert!(
        votable.contains("for_no_key_update"),
        "the tenant-filtered pg arm must keep the row lock, got: {votable}"
    );
    // Both halves of each match survive: the unfiltered arm is what a
    // non-tenant_scoped repository (and `across_tenants()`) still takes.
    // Both halves of every match survive. The unfiltered arm is what a
    // non-`tenant_scoped` repository — and `across_tenants()` — still
    // takes, so the target lookup appears twice at each of S1's two
    // backend arms and at S5, plus once in `reaction_of`'s probe: 3 * 2 + 1.
    assert_eq!(
        votable.matches("posts :: id . eq (target_id)").count(),
        7,
        "expected a tenant-filtered AND an unfiltered arm at S1 (both \
             backends) and S5, plus reaction_of's probe, got: {votable}"
    );
}

#[test]
fn votable_model_without_tenant_id_emits_no_tenant_scoping() {
    // AC: zero query cost. A model with no `tenant_id` column can have no
    // meaningful `tenant_scoped` repository — its own derived queries would not
    // compile — so the reaction queries must carry no tenant projection,
    // predicate, or runtime branch. The one tenant token that must still appear is
    // the discarded `__autumn_m2m_tenant_scope()?` call in each method: it carries
    // the cross-shard reject (PR #2177 — `across_tenants()` on a sharded repository
    // has no single right shard for a reaction), and on a plain repository it is a
    // constant `Ok(None)`.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();
    let votable = votable_slice(&generated);

    assert!(
        !votable.contains("tenant_id"),
        "a model without tenant_id must emit no tenant column, predicate, \
             or projection anywhere in the votable items, got: {votable}"
    );
    assert_eq!(
        votable
            .matches("self . __autumn_m2m_tenant_scope ()")
            .count(),
        2,
        "react() and reaction_of() must each still call the tenant-scope \
             method (discarded) so the cross-shard reject fires before any \
             connection is acquired, got: {votable}"
    );
    assert!(
        !votable.contains("__tenant"),
        "no tenant runtime branch may survive on a tenant-less model, \
             got: {votable}"
    );
}

#[test]
fn votable_emits_i64_primary_key_and_reactor_type_guards() {
    // Two compile-time guards the rest of the codegen silently assumes:
    //
    // * the whole reaction surface is typed on `i64` ids (both edge fks are
    //   `Int8`, `react(reactor_id: i64, target_id: i64)` binds them
    //   directly), so a UUID- or i32-keyed model must fail *at the model*;
    // * `by = <Reactor>` is otherwise never mentioned in the emitted code —
    //   the edge stores a bare `i64` — so a typo'd model name would compile
    //   silently unless its name resolution is forced.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("const _ : fn (& Post) -> i64"),
        "expected the i64-primary-key guard, got: {generated}"
    );
    assert!(
        generated.contains("PhantomData < User >"),
        "expected the reactor-type name-resolution guard, got: {generated}"
    );
}

#[test]
fn votable_react_returns_a_reaction_via_the_hidden_constructor() {
    // `Reaction` is `#[non_exhaustive]`, so the generated code — which
    // expands in the *application's* crate — cannot write a struct literal.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("repository :: Reaction :: __new"),
        "expected the Reaction to be built through its hidden constructor, \
             got: {generated}"
    );
    assert!(
        !generated.contains("Reaction { value"),
        "a struct literal would not compile downstream of #[non_exhaustive], \
             got: {generated}"
    );
}

#[test]
fn votable_react_fails_loudly_when_the_aggregate_update_hits_no_row() {
    // Defense in depth (S5): unreachable while S1's lock holds, but if the
    // lock strength ever regresses, committing an edge whose aggregate was
    // silently dropped is the one failure mode that leaves the two out of
    // sync forever.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("let __persisted : usize"),
        "expected the S5 update's affected-row count to be captured, got: {generated}"
    );
    assert!(
        generated.contains("if __persisted == 0"),
        "expected a zero-row S5 update to abort the transaction, got: {generated}"
    );
}

#[test]
fn votable_reaction_of_reads_on_a_read_connection() {
    // `reaction_of` is a read: it routes per the repository's ReadRoute
    // (replica-eligible) and must NOT mark the read-your-writes pin, which
    // acquiring the write connection would do. `react` keeps the write one.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        generated.contains("self . __autumn_m2m_read_conn ()"),
        "expected reaction_of to take a read connection, got: {generated}"
    );
    assert_eq!(
        generated.matches("__autumn_m2m_write_conn").count(),
        1,
        "expected exactly one write-connection acquisition (react's), got: {generated}"
    );
}

#[test]
fn votable_react_doc_warns_that_a_toggle_is_not_idempotent() {
    // A toggle is not idempotent, and the dangerous corollary is that a
    // blind retry of a timed-out call can invert the outcome. The generated
    // rustdoc must say so rather than claiming idempotence.
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        !generated.contains("Idempotent"),
        "react() is a toggle — the docs must not claim idempotence, got: {generated}"
    );
    assert!(
        generated.contains("Not idempotent"),
        "expected the toggle caveat in react()'s docs, got: {generated}"
    );
    assert!(
        generated.contains("idempotency key"),
        "expected the retry-safety guidance in react()'s docs, got: {generated}"
    );
    assert!(
        generated.contains("does not pin read-your-writes") || generated.contains("read route"),
        "expected reaction_of's read-routing note, got: {generated}"
    );
}

#[test]
fn votable_attribute_is_stripped_from_the_diesel_struct() {
    // `#[votable]` is consumed by `#[model]`; re-emitting it onto the
    // generated Diesel struct would fail with "cannot find attribute
    // `votable` in this scope".
    let generated = model_macro(
        quote! {},
        quote! {
            #[votable(by = User, aggregate = sum)]
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        !generated.contains("# [votable"),
        "the votable attribute must not leak onto the emitted struct, got: {generated}"
    );
}

#[test]
fn model_without_votable_emits_no_reaction_items() {
    // The reaction surface is opt-in: a model that never declares
    // `#[votable]` must not gain a trait, a hidden module, or dead code.
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub score: i64,
            }
        },
    )
    .to_string();

    assert!(
        !generated.contains("Reactions"),
        "expected no reactions trait without #[votable], got: {generated}"
    );
    assert!(
        !generated.contains("__autumn_votable"),
        "expected no hidden edge module without #[votable], got: {generated}"
    );
}

#[test]
fn lock_version_attr_detected_by_has_attr() {
    let field: syn::Field = syn::parse_quote! {
        #[lock_version]
        pub version: i32
    };
    assert!(has_attr(&field, "lock_version"));
}

#[test]
fn lock_version_field_is_excluded_from_new() {
    let field: syn::Field = syn::parse_quote! {
        #[lock_version]
        pub lock_version: i32
    };
    // A #[lock_version] field must be absent from NewModel (the DB
    // supplies the initial value via a DEFAULT constraint).
    assert!(excluded_from_new(&field));
}

#[test]
fn regular_field_is_not_excluded_from_new() {
    let field: syn::Field = syn::parse_quote! {
        pub title: String
    };
    assert!(!excluded_from_new(&field));
}

#[test]
fn id_field_is_still_excluded_from_new() {
    let field: syn::Field = syn::parse_quote! {
        #[id]
        pub id: i64
    };
    assert!(excluded_from_new(&field));
}

#[test]
fn position_attr_detected_by_has_attr() {
    let field: syn::Field = syn::parse_quote! {
        #[position]
        pub rank: i64
    };
    assert!(has_attr(&field, "position"));
}

#[test]
fn position_field_is_excluded_from_new() {
    let field: syn::Field = syn::parse_quote! {
        #[position]
        pub rank: i64
    };
    // A #[position] field must be absent from NewModel/UpdateModel — the
    // generated repository assigns and maintains it entirely (#1358).
    assert!(excluded_from_new(&field));
}

#[test]
fn position_bare_attribute_with_args_is_rejected() {
    let field: syn::Field = syn::parse_quote! {
        #[position(scope = "board_id")]
        pub rank: i64
    };
    let err = validate_field_schema_markers(&field).unwrap_err();
    assert!(
        err.to_string().contains("position"),
        "unexpected error: {err}"
    );
}

#[test]
fn position_attribute_is_stripped_from_the_diesel_struct() {
    // `#[position]` is consumed by `#[model]`; re-emitting it onto the
    // generated Diesel struct would fail with "cannot find attribute
    // `position` in this scope".
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Task {
                #[id]
                pub id: i64,
                #[position]
                pub rank: i64,
            }
        },
    )
    .to_string();

    assert!(
        !generated.contains("# [position]"),
        "the position attribute must not leak onto the emitted struct, got: {generated}"
    );
}

#[test]
fn position_field_excluded_from_new_and_update_structs() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Task {
                #[id]
                pub id: i64,
                pub title: String,
                #[position]
                pub rank: i64,
            }
        },
    )
    .to_string();

    let new_struct = generated
        .split("struct NewTask")
        .nth(1)
        .expect("NewTask struct should be emitted");
    let new_struct_body = &new_struct[..new_struct.find('}').unwrap_or(new_struct.len())];
    assert!(
        !new_struct_body.contains("rank"),
        "NewTask must not contain the server-managed position field, got: {new_struct_body}"
    );

    let update_struct = generated
        .split("struct UpdateTask")
        .nth(1)
        .expect("UpdateTask struct should be emitted");
    let update_struct_body =
        &update_struct[..update_struct.find('}').unwrap_or(update_struct.len())];
    assert!(
        !update_struct_body.contains("rank"),
        "UpdateTask must not contain the server-managed position field, got: {update_struct_body}"
    );
}

#[test]
fn encrypted_string_field_is_accepted() {
    let field: syn::Field = syn::parse_quote! {
        #[encrypted]
        pub token: String
    };
    assert!(validate_encrypted_field(&field).is_ok());
}

#[test]
fn encrypted_plus_searchable_is_rejected() {
    // Search indexes the stored ciphertext, so plaintext queries would miss —
    // the combination must be a compile error (#805).
    let field: syn::Field = syn::parse_quote! {
        #[encrypted]
        #[searchable]
        pub token: String
    };
    let err = validate_encrypted_field(&field).unwrap_err();
    assert!(err.to_string().contains("searchable"));
}

// ── #1384: `#[translatable]` field attribute ────────────────────────────

/// #1384 (Codex round 5): the locale-map schema is keyed on the
/// `#[translatable]` MARKER, not on the type's leaf name. An application
/// type that merely happens to be called `Translated` must keep its
/// ordinary `$ref`, or the advertised `OpenAPI` contract would silently
/// disagree with what that type actually serializes to.
#[test]
fn translatable_schema_is_keyed_on_the_attribute_not_the_type_name() {
    let generated = model_macro(
        quote! { table = "posts" },
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                #[translatable]
                pub title: ::autumn_web::i18n::Translated,
                // A user's OWN type with the same leaf name, unmarked.
                pub note: domain::Translated,
            }
        },
    )
    .to_string();

    // The marked field is described inline as a locale-tag -> string map,
    // so `autumn openapi` emits no reference to a component nothing
    // registers.
    assert!(
        generated.contains("additionalProperties"),
        "translatable field should carry an inline map schema"
    );
    // The unmarked look-alike still gets the ordinary `$ref` branch.
    assert!(
        generated.contains("components/schemas"),
        "an unmarked `Translated` look-alike must keep its $ref"
    );
}

/// A model with NO translatable field emits no inline map schema at all.
#[test]
fn an_unmarked_translated_lookalike_alone_emits_no_map_schema() {
    let generated = model_macro(
        quote! { table = "posts" },
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub note: domain::Translated,
            }
        },
    )
    .to_string();
    assert!(
        !generated.contains("additionalProperties"),
        "no `#[translatable]` field means no locale-map schema"
    );
}

// ── #1806: `#[collaborative]` field attribute ───────────────────────────

#[test]
fn collaborative_field_is_accepted_on_a_collab_text_column() {
    let field: syn::Field = syn::parse_quote! {
        #[collaborative]
        pub body: CollabText
    };
    assert!(validate_collaborative_field(&field).is_ok());
    let qualified: syn::Field = syn::parse_quote! {
        #[collaborative]
        pub body: ::autumn_web::collab::CollabText
    };
    assert!(validate_collaborative_field(&qualified).is_ok());
}

#[test]
fn collaborative_on_a_plain_string_is_rejected_with_the_fix() {
    let field: syn::Field = syn::parse_quote! {
        #[collaborative]
        pub body: String
    };
    let msg = validate_collaborative_field(&field)
        .unwrap_err()
        .to_string();
    assert!(msg.contains("CollabText"), "{msg}");
}

#[test]
fn collaborative_option_is_rejected() {
    // An empty document already models "no text", so a nullable column
    // would give two ways to say the same thing.
    let field: syn::Field = syn::parse_quote! {
        #[collaborative]
        pub body: Option<CollabText>
    };
    assert!(validate_collaborative_field(&field).is_err());
}

#[test]
fn collaborative_conflicting_markers_are_rejected_by_name() {
    for marker in [
        "encrypted",
        "classified",
        "searchable",
        "translatable",
        "normalize",
        "unique",
        "indexed",
        "id",
        "lock_version",
        "position",
        "state_machine",
    ] {
        // `Attribute` has no `Parse` impl of its own — attributes are
        // parsed as a list, so go through `parse_outer`.
        let parsed = syn::parse::Parser::parse_str(
            syn::Attribute::parse_outer,
            &format!("#[collaborative] #[{marker}]"),
        )
        .expect("both markers parse");
        let mut field: syn::Field = syn::parse_quote! { pub body: CollabText };
        field.attrs = parsed;
        let msg = validate_collaborative_field(&field)
            .unwrap_err()
            .to_string();
        assert!(
            msg.contains(marker),
            "the error must name the conflicting marker `{marker}`: {msg}"
        );
    }
}

#[test]
fn collaborative_renames_are_rejected_because_they_desync_the_registry() {
    let serde_renamed: syn::Field = syn::parse_quote! {
        #[collaborative]
        #[serde(rename = "text")]
        pub body: CollabText
    };
    assert!(validate_collaborative_field(&serde_renamed).is_err());

    let column_renamed: syn::Field = syn::parse_quote! {
        #[collaborative]
        #[diesel(column_name = "content")]
        pub body: CollabText
    };
    assert!(validate_collaborative_field(&column_renamed).is_err());
}

/// Every other way to give the column a wire name the registry does not
/// know. `flatten` is the one that hides best: the field still *exists*,
/// but its `elems` and `pending` are emitted at the row's top level, so
/// `CollabResolver`'s lookup of the registered name finds nothing and the
/// conflict quietly falls back to last-write-wins.
#[test]
fn collaborative_rejects_every_serde_wire_name_override() {
    for attr in [
        quote! { #[serde(flatten)] },
        quote! { #[serde(alias = "text")] },
        quote! { #[serde(rename = "text")] },
    ] {
        let field: syn::Field = syn::parse_quote! {
            #[collaborative]
            #attr
            pub body: CollabText
        };
        let msg = validate_collaborative_field(&field)
            .expect_err("the override must be refused")
            .to_string();
        assert!(
            msg.contains("CollabResolver"),
            "the error must say what breaks: {msg}"
        );
    }
}

/// And every way to drop the column from the serialized row, which leaves
/// the resolver nothing to merge for the same end result.
#[test]
fn collaborative_rejects_serialization_omissions() {
    for attr in [
        quote! { #[serde(skip_serializing)] },
        quote! { #[serde(skip_serializing_if = "Option::is_none")] },
        quote! { #[serde(default)] },
        quote! { #[serde(skip_deserializing)] },
        quote! { #[private] },
    ] {
        let field: syn::Field = syn::parse_quote! {
            #[collaborative]
            #attr
            pub body: CollabText
        };
        assert!(
            validate_collaborative_field(&field).is_err(),
            "an omitted collaborative column cannot be merged: {}",
            quote! { #attr }
        );
    }
}

/// The marker never reaches the Diesel derives, and the generated surface
/// is keyed on the Rust field name.
#[test]
fn collaborative_emits_the_field_surface_and_strips_the_marker() {
    let generated = model_macro(
        quote! { table = "notes" },
        quote! {
            pub struct Note {
                #[id]
                pub id: i64,
                #[collaborative]
                pub body: ::autumn_web::collab::CollabText,
                pub title: String,
            }
        },
    )
    .to_string();

    for expected in [
        "__AUTUMN_COLLABORATIVE_COLUMNS",
        "collaborative_fields",
        "fn collaborative",
        "fn collaborative_mut",
        "fn body_text",
        "fn body_insert",
        "fn body_remove",
        "fn body_set_text",
        "fn body_merge",
        "CollaborativeColumnDescriptor",
    ] {
        assert!(
            generated.contains(expected),
            "expected the generated model to carry `{expected}`"
        );
    }
    assert!(
        !generated.contains("# [collaborative]"),
        "the marker must be stripped before the Diesel derives see it"
    );
}

/// A container `rename_all` desyncs the registry from the serialized key,
/// which would make `CollabResolver` miss the field and silently fall
/// back to last-write-wins — the loss the feature exists to prevent.
#[test]
fn collaborative_rejects_a_container_rename_all() {
    let generated = model_macro(
        quote! { table = "notes" },
        quote! {
            #[serde(rename_all = "camelCase")]
            pub struct Note {
                #[id]
                pub id: i64,
                #[collaborative]
                pub note_body: ::autumn_web::collab::CollabText,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("rename_all") && generated.contains("compile_error"),
        "expected a compile error naming the conflict, got: {generated}"
    );
}

/// The advertised schema must require `elems`, because the wire type does.
#[test]
fn collaborative_schema_requires_the_elements_array() {
    let generated = model_macro(
        quote! { table = "notes" },
        quote! {
            pub struct Note {
                #[id]
                pub id: i64,
                #[collaborative]
                pub body: ::autumn_web::collab::CollabText,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("\"required\""),
        "the collaborative field's schema must mark `elems` required"
    );
    // An element record described as a bare object tells a client
    // nothing: it cannot tell that an id is a string, not an object.
    for part in ["\"deleted\"", "\"minLength\"", "\"oneOf\""] {
        assert!(
            generated.contains(part),
            "the collaborative field's schema must describe its elements and \
                 its pending operations; {part} is missing"
        );
    }
}

/// A model with no collaborative field expands as before: no const with a
/// name, no registry entry, no accessors.
#[test]
fn a_model_without_the_marker_registers_no_collaborative_column() {
    let generated = model_macro(
        quote! { table = "notes" },
        quote! {
            pub struct Note {
                #[id]
                pub id: i64,
                // A user's OWN type with the same leaf name, unmarked.
                pub body: domain::CollabText,
            }
        },
    )
    .to_string();
    assert!(
        !generated.contains("CollaborativeColumnDescriptor"),
        "an unmarked look-alike must register nothing"
    );
    assert!(
        !generated.contains("fn body_text"),
        "an unmarked look-alike must gain no accessors"
    );
}

#[test]
fn translatable_field_is_accepted_on_a_translated_column() {
    let field: syn::Field = syn::parse_quote! {
        #[translatable]
        pub title: Translated
    };
    assert!(validate_translatable_field(&field).is_ok());
    let qualified: syn::Field = syn::parse_quote! {
        #[translatable]
        pub title: ::autumn_web::i18n::Translated
    };
    assert!(validate_translatable_field(&qualified).is_ok());
}

#[test]
fn translatable_on_a_plain_string_is_rejected_with_the_fix() {
    let field: syn::Field = syn::parse_quote! {
        #[translatable]
        pub title: String
    };
    let err = validate_translatable_field(&field).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("Translated"), "{msg}");
}

#[test]
fn translatable_option_is_rejected() {
    // The container itself models "no translation" (an empty map), so a
    // nullable column would give two ways to say the same thing.
    let field: syn::Field = syn::parse_quote! {
        #[translatable]
        pub title: Option<Translated>
    };
    assert!(validate_translatable_field(&field).is_err());
}

#[test]
fn translatable_plus_encrypted_is_rejected() {
    let field: syn::Field = syn::parse_quote! {
        #[translatable]
        #[encrypted]
        pub title: Translated
    };
    let err = validate_translatable_field(&field).unwrap_err();
    assert!(err.to_string().contains("encrypted"), "{err}");
}

#[test]
fn translatable_plus_searchable_is_rejected() {
    // The stored column is a JSON container; a tsvector built from it
    // would index JSON punctuation and locale tags, not the prose.
    let field: syn::Field = syn::parse_quote! {
        #[translatable]
        #[searchable]
        pub title: Translated
    };
    let err = validate_translatable_field(&field).unwrap_err();
    assert!(err.to_string().contains("searchable"), "{err}");
}

#[test]
fn translatable_plus_equality_markers_are_rejected() {
    for marker in [
        "unique",
        "indexed",
        "normalize",
        "id",
        "lock_version",
        "position",
    ] {
        let marker_ident = syn::Ident::new(marker, proc_macro2::Span::call_site());
        let field: syn::Field = syn::parse_quote! {
            #[translatable]
            #[#marker_ident]
            pub title: Translated
        };
        assert!(
            validate_translatable_field(&field).is_err(),
            "`#[{marker}]` must not combine with `#[translatable]`"
        );
    }
}

#[test]
fn translatable_model_emits_accessors_and_registry() {
    let generated = model_macro(
        quote! { table = "posts" },
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                #[translatable]
                pub title: ::autumn_web::i18n::Translated,
                pub body: String,
            }
        },
    )
    .to_string();

    // The attribute is stripped from the emitted struct (rustc has no
    // `#[translatable]` attribute of its own).
    let query_struct = generated
        .split("pub struct Post")
        .nth(1)
        .expect("Post struct emitted");
    let body = &query_struct[..query_struct.find('}').unwrap_or(query_struct.len())];
    assert!(
        !body.contains("translatable"),
        "attr must be stripped: {body}"
    );

    // Per-field accessors (AC2 / AC5).
    for expected in [
        "fn title_localized",
        "fn title_in",
        "fn set_title",
        "fn title_locales",
        "fn title_is_translated",
    ] {
        assert!(generated.contains(expected), "missing {expected}");
    }
    // Model-level, field-name-keyed surface (AC5 wording).
    for expected in [
        "fn translatable_fields",
        "fn available_locales",
        "fn is_translated",
        "fn localized",
        "__AUTUMN_TRANSLATABLE_COLUMNS",
    ] {
        assert!(generated.contains(expected), "missing {expected}");
    }
    // Registry submission (AC5 observability from outside the model).
    assert!(generated.contains("TranslatableColumnDescriptor"));
}

#[test]
fn model_without_translatable_fields_emits_no_translatable_accessors() {
    // AC7: purely additive — a model that opts out is untouched apart from
    // the always-emitted (empty) column constant.
    let generated = model_macro(
        quote! { table = "posts" },
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    )
    .to_string();
    assert!(!generated.contains("TranslatableColumnDescriptor"));
    assert!(!generated.contains("fn translatable_fields"));
    assert!(!generated.contains("fn available_locales"));
    assert!(generated.contains("__AUTUMN_TRANSLATABLE_COLUMNS"));
}

// ── #1191: `#[searchable(embed)]` parsing ───────────────────────────────

#[test]
fn tenant_id_detection_requires_a_tenant_id_shaped_column() {
    assert!(is_tenant_id_shaped(&syn::parse_quote!(String)));
    assert!(is_tenant_id_shaped(&syn::parse_quote!(Option<String>)));
    assert!(is_tenant_id_shaped(&syn::parse_quote!(
        ::std::option::Option<::std::string::String>
    )));
    assert!(is_tenant_id_shaped(&syn::parse_quote!(TenantId)));
    assert!(is_tenant_id_shaped(&syn::parse_quote!(
        ::autumn_web::tenancy::TenantId
    )));
    assert!(is_tenant_id_shaped(&syn::parse_quote!(Option<TenantId>)));
    // An unrelated `tenant_id: i64` must NOT make the index tenant-scoped.
    assert!(!is_tenant_id_shaped(&syn::parse_quote!(i64)));
    assert!(!is_tenant_id_shaped(&syn::parse_quote!(Option<i64>)));
    assert!(!is_tenant_id_shaped(&syn::parse_quote!(Uuid)));
}

#[test]
fn a_non_string_tenant_id_column_does_not_make_the_index_tenant_scoped() {
    let input: TokenStream = quote! {
        #[searchable]
        pub struct Reading {
            #[id]
            pub id: i64,
            #[searchable]
            pub label: String,
            // A sensor reading's "tenant_id" that is really a device id.
            pub tenant_id: i64,
        }
    };
    let expanded = model_macro(quote! {}, input).to_string();
    assert!(expanded.contains("SearchIndexed for Reading"), "{expanded}");
    // The tenant extraction (and the tenant_scoped flag) must be absent.
    assert!(
        !expanded.contains("__autumn_tenant"),
        "a non-String tenant_id must not be extracted: {expanded}"
    );
}

/// #1771: a rename on the blind-index companion would leave the token
/// unprotected under a name version history, the log filter and the CSV
/// export do not look for.
#[test]
fn a_renamed_blind_index_companion_is_refused() {
    for rename in [
        quote! { #[serde(rename = "lookup")] },
        quote! { #[diesel(column_name = lookup)] },
    ] {
        let input: TokenStream = quote! {
            pub struct Note {
                pub id: i32,
                #[confidential(blind_index)]
                pub body: autumn_web::confidential::Sealed,
                #rename
                pub body_bidx: autumn_web::confidential::BlindIndex,
            }
        };
        let expanded = model_macro(quote! { table = "notes" }, input).to_string();
        assert!(
            expanded.contains("is a blind-index companion"),
            "a renamed companion must be refused: {expanded}"
        );
    }
}

/// #1771: a marker that keeps the companion out of the insert leaves the
/// client-computed token with nowhere to go.
#[test]
fn a_write_excluded_blind_index_companion_is_refused() {
    for marker in [
        quote! { #[default] },
        quote! { #[id] },
        quote! { #[lock_version] },
        quote! { #[position] },
    ] {
        let input: TokenStream = quote! {
            pub struct Note {
                pub id: i32,
                #[confidential(blind_index)]
                pub body: autumn_web::confidential::Sealed,
                #marker
                pub body_bidx: autumn_web::confidential::BlindIndex,
            }
        };
        let expanded = model_macro(quote! { table = "notes" }, input).to_string();
        assert!(
            expanded.contains("is a blind-index companion"),
            "a write-excluded companion must be refused: {expanded}"
        );
    }
}

/// #1771: a container conversion decides the serialized keys, so a registry
/// keyed on the model's own field names cannot see the sealed column through
/// it — and version history snapshots the model through `Serialize`.
#[test]
fn a_serde_shape_conversion_on_a_confidential_model_is_refused() {
    for conversion in [
        quote! { #[serde(into = "Wire")] },
        quote! { #[serde(from = "Wire")] },
        quote! { #[serde(try_from = "Wire")] },
        quote! { #[serde(transparent)] },
    ] {
        let input: TokenStream = quote! {
            #conversion
            pub struct Note {
                pub id: i32,
                #[confidential]
                pub body: autumn_web::confidential::Sealed,
            }
        };
        let expanded = model_macro(quote! { table = "notes" }, input).to_string();
        assert!(
            expanded.contains("cannot be combined with `#[confidential]` fields"),
            "a reshaped confidential model must be refused: {expanded}"
        );
    }
}

/// #1771: the container-level counterpart of the field-level omission rule.
/// Written on the struct, one attribute reaches both columns without either
/// of them carrying an attribute of its own.
#[test]
fn a_serde_container_default_on_a_confidential_model_is_refused() {
    for container in [
        quote! { #[serde(default)] },
        quote! { #[serde(default = "seed")] },
    ] {
        let input: TokenStream = quote! {
            #container
            pub struct Note {
                pub id: i32,
                #[confidential(blind_index)]
                pub body: autumn_web::confidential::Sealed,
                pub body_bidx: autumn_web::confidential::BlindIndex,
            }
        };
        let expanded = model_macro(quote! { table = "notes" }, input).to_string();
        assert!(
            expanded.contains("cannot be combined with `#[confidential]` fields"),
            "a container-level serde default must be refused: {expanded}"
        );
    }
}

/// #1771: both wrappers implement `Default`, so an omitted value is not an
/// error. The sealed field becomes an envelope no key opens; the companion
/// becomes a random token that matches no envelope.
#[test]
fn a_confidential_field_omitted_on_input_is_refused() {
    for (sealed_attr, companion_attr) in [
        (quote! { #[serde(default)] }, quote! {}),
        (quote! { #[serde(default = "seed")] }, quote! {}),
        (quote! { #[serde(skip_deserializing)] }, quote! {}),
        (quote! {}, quote! { #[serde(default)] }),
        (quote! {}, quote! { #[serde(default = "seed")] }),
        (quote! {}, quote! { #[serde(skip_deserializing)] }),
    ] {
        let input: TokenStream = quote! {
            pub struct Note {
                pub id: i32,
                #sealed_attr
                #[confidential(blind_index)]
                pub body: autumn_web::confidential::Sealed,
                #companion_attr
                pub body_bidx: autumn_web::confidential::BlindIndex,
            }
        };
        let expanded = model_macro(quote! { table = "notes" }, input).to_string();
        assert!(
            expanded.contains("compile_error"),
            "a confidential column the client may omit must be refused: {expanded}"
        );
    }
}

/// #1771: an alias is accepted on the way in, so a request could deliver the
/// envelope or the token under a name no filter knows; `flatten` removes the
/// key entirely.
#[test]
fn a_serde_alias_or_flatten_on_a_confidential_field_or_companion_is_refused() {
    for (sealed_attr, companion_attr) in [
        (quote! { #[serde(alias = "lookup")] }, quote! {}),
        (quote! {}, quote! { #[serde(alias = "lookup")] }),
        (quote! { #[serde(flatten)] }, quote! {}),
        (quote! {}, quote! { #[serde(flatten)] }),
    ] {
        let input: TokenStream = quote! {
            pub struct Note {
                pub id: i32,
                #sealed_attr
                #[confidential(blind_index)]
                pub body: autumn_web::confidential::Sealed,
                #companion_attr
                pub body_bidx: autumn_web::confidential::BlindIndex,
            }
        };
        let expanded = model_macro(quote! { table = "notes" }, input).to_string();
        assert!(
            expanded.contains("compile_error"),
            "an aliased confidential column must be refused: {expanded}"
        );
    }
}

/// #1771: a skipped column never reaches the version-history snapshot, which
/// is built from the `Serialize` view, so it would leave no "changed" marker.
/// `skip_serializing_if` counts: a predicate true on both sides of an update
/// omits the column from both snapshots.
#[test]
fn a_confidential_field_that_skips_serialization_is_refused() {
    for (skip, named) in [
        (quote! { #[private] }, "private"),
        (
            quote! { #[serde(skip_serializing)] },
            "serde(skip_serializing)",
        ),
        (
            quote! { #[serde(skip_serializing_if = "always")] },
            "serde(skip_serializing_if = ...)",
        ),
    ] {
        let input: TokenStream = quote! {
            pub struct Note {
                pub id: i32,
                #skip
                #[confidential]
                pub body: autumn_web::confidential::Sealed,
            }
        };
        let expanded = model_macro(quote! { table = "notes" }, input).to_string();
        assert!(
            expanded.contains(&format!("cannot use `#[{named}]`")),
            "a skipped confidential column must be refused by name: {expanded}"
        );
    }
}

/// The companion is accepted when it is not renamed.
#[test]
fn a_plain_blind_index_companion_is_accepted() {
    let input: TokenStream = quote! {
        pub struct Note {
            pub id: i32,
            #[confidential(blind_index)]
            pub body: autumn_web::confidential::Sealed,
            pub body_bidx: autumn_web::confidential::BlindIndex,
        }
    };
    let expanded = model_macro(quote! { table = "notes" }, input).to_string();
    assert!(!expanded.contains("compile_error"), "{expanded}");
    assert!(
        expanded.contains("__AUTUMN_CONFIDENTIAL_COLUMNS"),
        "{expanded}"
    );
}

#[test]
fn searchable_embed_flag_is_parsed_alongside_the_weight() {
    let field: syn::Field = syn::parse_quote! {
        #[searchable(weight = "B", embed)]
        pub body: String
    };
    let cfg = parse_field_searchable(&field).expect("parses");
    assert!(cfg.embed);
    assert!(matches!(
        cfg.kind,
        FieldSearchable::SearchableWithWeight(ref w) if w == "B"
    ));
}

#[test]
fn searchable_embed_alone_defaults_the_weight() {
    let field: syn::Field = syn::parse_quote! {
        #[searchable(embed)]
        pub body: String
    };
    let cfg = parse_field_searchable(&field).expect("parses");
    assert!(cfg.embed);
    assert!(matches!(cfg.kind, FieldSearchable::SearchableDefault));
}

#[test]
fn searchable_without_embed_leaves_the_flag_off() {
    let field: syn::Field = syn::parse_quote! {
        #[searchable(weight = "A")]
        pub title: String
    };
    assert!(!parse_field_searchable(&field).expect("parses").embed);

    let bare: syn::Field = syn::parse_quote! {
        #[searchable]
        pub title: String
    };
    assert!(!parse_field_searchable(&bare).expect("parses").embed);

    let none: syn::Field = syn::parse_quote! {
        pub title: String
    };
    let cfg = parse_field_searchable(&none).expect("parses");
    assert!(!cfg.embed);
    assert!(matches!(cfg.kind, FieldSearchable::NotSearchable));
}

#[test]
fn unknown_searchable_key_names_the_supported_set() {
    let field: syn::Field = syn::parse_quote! {
        #[searchable(vectorize)]
        pub body: String
    };
    let err = parse_field_searchable(&field).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("weight"), "{message}");
    assert!(message.contains("embed"), "{message}");
}

#[test]
fn duplicate_embed_is_rejected() {
    let field: syn::Field = syn::parse_quote! {
        #[searchable(embed, embed)]
        pub body: String
    };
    let err = parse_field_searchable(&field).unwrap_err();
    assert!(err.to_string().contains("duplicate"), "{err}");
}

#[test]
fn two_embed_fields_are_rejected_by_the_model_macro() {
    // A record has ONE embedding; two `embed` fields is ambiguous, so it
    // must be a compile error rather than a silent last-wins.
    let input: TokenStream = quote! {
        #[searchable(language = "english")]
        pub struct Article {
            #[id]
            pub id: i64,
            #[searchable(weight = "A", embed)]
            pub title: String,
            #[searchable(weight = "B", embed)]
            pub body: String,
        }
    };
    let expanded = model_macro(quote! {}, input).to_string();
    assert!(
        expanded.contains("only one field may be marked"),
        "{expanded}"
    );
}

#[test]
fn embed_without_a_model_level_searchable_is_rejected() {
    // `#[searchable(embed)]` on a field of a model that is not itself
    // `#[searchable]` would produce an index nothing ever queries.
    let input: TokenStream = quote! {
        pub struct Article {
            #[id]
            pub id: i64,
            #[searchable(embed)]
            pub body: String,
        }
    };
    let expanded = model_macro(quote! {}, input).to_string();
    assert!(
        expanded.contains("requires the model to be marked"),
        "{expanded}"
    );
}

// ── #1654: compile-time data classification ─────────────────────────

fn classified_model() -> String {
    model_macro(
        quote! {},
        quote! {
            pub struct Customer {
                #[id]
                pub id: i64,
                pub name: String,
                #[classified]
                pub email: String,
            }
        },
    )
    .to_string()
}

#[test]
fn a_classified_column_is_generated_as_the_taint_wrapper() {
    let generated = classified_model();
    assert!(
        generated.contains("classify :: Classified < String , CustomerEmailClassified >"),
        "the read struct must carry the classification on the type: {generated}"
    );
    assert!(
        generated.contains("serialize_as = :: autumn_web :: classify :: ClassifiedText"),
        "the column must round-trip through the opaque Diesel wrapper: {generated}"
    );
}

#[test]
fn the_write_structs_carry_the_classification_too() {
    // #1654 review round 2 (P1): `NewCustomer`/`UpdateCustomer` are the
    // primary way an application *receives* a classified value, and their
    // fields are `pub`. Leaving them as a bare `String` meant a handler
    // could move the plaintext straight into a serializable view --
    // `Json(View { email: input.email })` -- releasing personal data with
    // no boundary and no audit record. `skip_serializing` only stops the
    // write struct itself from being serialized; it does nothing about the
    // value being moved out of it.
    let generated = classified_model();
    let write_structs = generated
        .split("pub struct NewCustomer")
        .nth(1)
        .expect("the generated write structs");
    assert!(
        write_structs.contains("classify :: Classified < String , CustomerEmailClassified >"),
        "NewCustomer must carry the classification on the field type: {write_structs}"
    );
    assert!(
        write_structs.contains(
            "Patch < :: autumn_web :: classify :: Classified < String , \
                 CustomerEmailClassified > >"
        ),
        "UpdateCustomer's patch field must carry it too: {write_structs}"
    );
    // The unclassified column is untouched, so this is not a blanket rewrite.
    assert!(
        write_structs.contains("pub name : String"),
        "an unclassified column must stay exactly as declared: {write_structs}"
    );
}

#[test]
fn a_classified_model_does_not_derive_serialize() {
    let generated = classified_model();
    // `Deserialize` stays: taking personal data in is not a release.
    assert!(
        generated.contains("derive (:: serde :: Deserialize)"),
        "{generated}"
    );
    assert!(
        !generated.contains("derive (:: serde :: Serialize , :: serde :: Deserialize) ] # [ doc"),
        "{generated}"
    );
    let query_struct = generated
        .split("pub struct Customer")
        .next()
        .expect("query struct preamble");
    assert!(
        !query_struct.contains(":: serde :: Serialize"),
        "the read struct must not implement Serialize: {query_struct}"
    );
}

#[test]
fn a_classified_column_publishes_its_field_marker_and_manifest_row() {
    let generated = classified_model();
    assert!(
        generated.contains("struct CustomerEmailClassified"),
        "{generated}"
    );
    assert!(
        generated.contains("classify :: ClassifiedField for CustomerEmailClassified"),
        "{generated}"
    );
    assert!(
        generated.contains("ClassifiedFieldDescriptor"),
        "the column must reach the data-flow manifest: {generated}"
    );
    assert!(
        generated.contains("module_path !"),
        "the manifest identity must have module path and crate version so \
             two `Customer`s cannot share a row: {generated}"
    );
    // This crate is the defining crate here, so its own version is the oracle.
    let version = compat_version(
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
        env!("CARGO_PKG_VERSION_PRE"),
    );
    assert_eq!(
        generated.matches(&format!("\"@{version}\"")).count(),
        2,
        "marker and descriptor must both carry the crate version: {generated}"
    );
    assert!(
        generated.contains("Classification :: PersonalData"),
        "{generated}"
    );
}

#[test]
fn compat_version_keeps_only_the_semver_incompatible_part() {
    // A patch or compatible bump must not change the manifest key.
    assert_eq!(compat_version("2", "7", "3", ""), "2");
    assert_eq!(compat_version("1", "0", "9", ""), "1");
    // Before 1.0 a minor bump is the breaking one.
    assert_eq!(compat_version("0", "8", "4", ""), "0.8");
    // Before 0.1 each patch release is incompatible.
    assert_eq!(compat_version("0", "0", "1", ""), "0.0.1");
    assert_eq!(compat_version("0", "0", "2", ""), "0.0.2");
    // Cargo matches a prerelease only with the same exact version.
    assert_eq!(compat_version("1", "0", "0", "alpha.1"), "1.0.0-alpha.1");
    assert_eq!(compat_version("1", "0", "0", "beta.1"), "1.0.0-beta.1");
    assert_eq!(compat_version("1", "1", "0", "alpha.1"), "1.1.0-alpha.1");
    assert_eq!(compat_version("0", "8", "0", "rc.1"), "0.8.0-rc.1");
}

#[test]
fn the_factory_carries_the_classification_too() {
    // #2373. The generated factory was the last struct of the family still
    // holding plaintext: `Customer::factory().email` was a public `String`,
    // so it could be moved into a serializable view with no boundary and no
    // audit record, and the factory's derived `Debug` printed the real
    // value. Classifying only at `build()` time is too late -- the
    // plaintext is readable on the factory for its whole lifetime. The
    // factory is emitted in every build, not just tests.
    let generated = classified_model();
    // Scope to the struct body: everything after the header up to its
    // closing brace. Splitting alone would match the whole rest of the
    // expansion and pass on any other struct's classified field.
    let after = generated
        .split("pub struct CustomerFactory")
        .nth(1)
        .expect("the generated factory struct");
    let factory = &after[..after.find('}').expect("struct body ends")];
    assert!(
        factory.contains("classify :: Classified < String , CustomerEmailClassified >"),
        "the factory field must carry the classification: {factory}"
    );
    assert!(
        factory.contains("pub name : String"),
        "an unclassified column must stay exactly as declared: {factory}"
    );
}

#[test]
fn the_factory_debug_redacts_a_classified_column() {
    let generated = classified_model();
    let factory_debug = generated
        .split("impl :: core :: fmt :: Debug for CustomerFactory")
        .nth(1)
        .expect("the factory must get a redacting Debug, not a derived one");
    let body = &factory_debug[..factory_debug.len().min(400)];
    assert!(
        body.contains("<classified>"),
        "the factory's Debug must redact the classified column: {body}"
    );
}

#[test]
fn the_write_structs_never_serialize_a_classified_column() {
    // The companion to `the_write_structs_carry_the_classification_too`:
    // the wrapper stops the value being moved out, and `skip_serializing`
    // stops the write struct itself from carrying it into a response body.
    // `skip_serializing` (not `skip`) keeps `Deserialize` intact, which is
    // what makes the create/PATCH bodies decode at all.
    let generated = classified_model();
    assert!(
        generated.contains("serde (skip_serializing)"),
        "the write structs must not serialize a classified column: {generated}"
    );
}

#[test]
fn the_changeset_writes_a_classified_column_through_the_opaque_column_type() {
    let generated = classified_model();
    let changeset = generated
        .split("pub struct __CustomerChangeset")
        .nth(1)
        .expect("the generated changeset");
    assert!(
        changeset.contains("ClassifiedText < CustomerEmailClassified >"),
        "the changeset must write through the opaque Diesel type: {changeset}"
    );
    assert!(
        changeset.contains(
            "Option < :: autumn_web :: classify :: Classified < String , \
                 CustomerEmailClassified > >"
        ),
        "and hold the wrapper, not the plaintext: {changeset}"
    );
}

#[test]
fn a_classified_column_is_redacted_from_debug() {
    let generated = classified_model();
    assert!(generated.contains("<classified>"), "{generated}");
}

#[test]
fn a_classified_model_refuses_the_durable_commit_hook_payload() {
    let generated = classified_model();
    assert!(
        generated.contains("durable commit-hook payload"),
        "the second, unclassified copy of the record must be refused: {generated}"
    );
}

#[test]
fn a_classified_column_is_not_client_filterable_or_sortable() {
    // `?filter[email]=` and `?sort=email` are client-controlled. A
    // classified column in either allowlist is an equality oracle and an
    // ordering leak that compiles, with no boundary and no manifest row.
    let generated = classified_model();
    let filters_start = generated
        .find("fn __autumn_list_apply_filters")
        .expect("filter helper must be generated");
    let orders_start = generated
        .find("fn __autumn_list_apply_order")
        .expect("order helper must be generated");
    let filters = &generated[filters_start..orders_start];
    assert!(filters.contains("\"name\""), "{filters}");
    assert!(!filters.contains("\"email\""), "{filters}");
    // The order helper is the last item in its `impl` block; bound the slice
    // so the rest of the expansion (which legitimately names the column)
    // cannot satisfy the assertion.
    let orders_end = generated[orders_start..]
        .find("} impl ")
        .map_or(generated.len(), |o| orders_start + o);
    let orders = &generated[orders_start..orders_end];
    assert!(orders.contains("\"name\""), "{orders}");
    assert!(!orders.contains("\"email\""), "{orders}");
}

#[test]
fn a_column_hidden_by_serde_is_not_client_filterable_or_sortable() {
    let generated = model_macro(
        quote! { table = "members" },
        quote! {
            pub struct Member {
                #[id]
                pub id: i64,
                pub name: String,
                #[serde(skip)]
                pub skipped: String,
                #[serde(default, skip_serializing)]
                pub write_only: i64,
                #[private]
                pub private: String,
                #[serde(skip_deserializing)]
                pub read_only: String,
                #[serde(skip_serializing_if = "String::is_empty")]
                pub often_shown: String,
            }
        },
    )
    .to_string();
    let helpers_start = generated
        .find("fn __autumn_list_apply_filters")
        .expect("filter helper must be generated");
    let orders_start = generated
        .find("fn __autumn_list_apply_order")
        .expect("order helper must be generated");
    let orders_end = generated[orders_start..]
        .find("} impl ")
        .map_or(generated.len(), |o| orders_start + o);
    for helper in [
        &generated[helpers_start..orders_start],
        &generated[orders_start..orders_end],
    ] {
        for hidden in ["\"skipped\"", "\"write_only\"", "\"private\""] {
            assert!(!helper.contains(hidden), "{hidden} in {helper}");
        }
        for shown in ["\"name\"", "\"read_only\"", "\"often_shown\""] {
            assert!(helper.contains(shown), "{shown} not in {helper}");
        }
    }
}

#[test]
fn every_model_publishes_its_classified_column_list() {
    assert!(
        classified_model().contains("__AUTUMN_CLASSIFIED_COLUMNS"),
        "the column list is what a surface with no compile-time view of the model reads"
    );
}

#[test]
fn classified_is_rejected_on_the_tenant_isolation_key() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Customer {
                #[id]
                pub id: i64,
                #[classified]
                pub tenant_id: String,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot be applied to `tenant_id`"),
        "{generated}"
    );
}

#[test]
fn an_unclassified_model_is_completely_unchanged() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Widget {
                #[id]
                pub id: i64,
                pub label: String,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("derive (:: serde :: Serialize , :: serde :: Deserialize)"),
        "{generated}"
    );
    assert!(!generated.contains("Classified"), "{generated}");
    assert!(!generated.contains("<classified>"), "{generated}");
}

#[test]
fn classified_is_rejected_on_a_non_string_column() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Customer {
                #[id]
                pub id: i64,
                #[classified]
                pub age: i32,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("only supported on non-null `String` fields"),
        "{generated}"
    );
}

#[test]
fn classified_rejects_an_unknown_tier() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Customer {
                #[id]
                pub id: i64,
                #[classified(top_secret)]
                pub email: String,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("unsupported `#[classified]` tier"),
        "{generated}"
    );
}

#[test]
fn classified_rejects_conflicting_column_markers() {
    for marker in ["encrypted", "searchable", "normalize", "state_machine"] {
        let marker_ident = format_ident!("{marker}");
        let extra = if marker == "normalize" {
            quote! { #[#marker_ident(trim)] }
        } else if marker == "state_machine" {
            quote! { #[#marker_ident(transitions(a -> b))] }
        } else {
            quote! { #[#marker_ident] }
        };
        let generated = model_macro(
            quote! {},
            quote! {
                pub struct Customer {
                    #[id]
                    pub id: i64,
                    #[classified]
                    #extra
                    pub email: String,
                }
            },
        )
        .to_string();
        assert!(
            generated.contains("cannot be combined with"),
            "`#[classified]` + `#[{marker}]` must be rejected: {generated}"
        );
    }
}

#[test]
fn classified_rejects_an_unknown_tier_behind_a_bare_marker() {
    // The bare marker must not short-circuit validation of the attributes
    // after it, or the column is recorded as `personal_data` while the tier
    // the author asked for is silently dropped.
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Customer {
                #[id]
                pub id: i64,
                #[classified]
                #[classified(top_secret)]
                pub email: String,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("unsupported `#[classified]` tier"),
        "{generated}"
    );
}

#[test]
fn classified_rejects_a_custom_serde_adapter() {
    for adapter in [
        quote! { #[serde(with = "my_codec")] },
        quote! { #[serde(serialize_with = "my_ser")] },
        quote! { #[serde(deserialize_with = "my_de")] },
    ] {
        let generated = model_macro(
            quote! {},
            quote! {
                pub struct Customer {
                    #[id]
                    pub id: i64,
                    #[classified]
                    #adapter
                    pub email: String,
                }
            },
        )
        .to_string();
        assert!(
            generated.contains("cannot be combined with `#[serde(with"),
            "{generated}"
        );
    }
}

#[test]
fn a_conflicting_marker_reports_the_conflict_not_the_string_rule() {
    // `#[translatable]` implies a non-`String` column, so checking the type
    // first would bury the reason that tells the author what to do.
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Customer {
                #[id]
                pub id: i64,
                #[classified]
                #[translatable]
                pub bio: Translated,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot be combined with `#[translatable]`"),
        "{generated}"
    );
}

#[test]
fn classified_rejects_a_serde_rename() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Customer {
                #[id]
                pub id: i64,
                #[classified]
                #[serde(rename = "e_mail")]
                pub email: String,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("cannot use `#[serde(rename"),
        "{generated}"
    );
}

#[test]
fn the_field_marker_camel_cases_a_multi_word_column() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Customer {
                #[id]
                pub id: i64,
                #[classified]
                pub home_address_line: String,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("struct CustomerHomeAddressLineClassified"),
        "{generated}"
    );
}

#[test]
fn searchable_model_emits_the_search_indexed_impl() {
    let input: TokenStream = quote! {
        #[searchable(language = "english")]
        pub struct Article {
            #[id]
            pub id: i64,
            #[searchable(weight = "A")]
            pub title: String,
            #[searchable(weight = "B", embed)]
            pub body: String,
        }
    };
    let expanded = model_macro(quote! {}, input).to_string();
    assert!(expanded.contains("SearchIndexed for Article"), "{expanded}");
    assert!(expanded.contains("SEARCH_EMBED_FIELD"), "{expanded}");
}

#[test]
fn non_searchable_model_emits_no_search_indexed_impl() {
    let input: TokenStream = quote! {
        pub struct Article {
            #[id]
            pub id: i64,
            pub title: String,
        }
    };
    let expanded = model_macro(quote! {}, input).to_string();
    assert!(
        !expanded.contains("SearchIndexed for Article"),
        "{expanded}"
    );
}

#[test]
fn searchable_model_with_a_non_i64_key_emits_no_search_indexed_impl() {
    // The plugin index keys on `i64` (as the in-core FTS already does), so
    // a `Uuid`-keyed model keeps its #842 behaviour and simply has no
    // pluggable index — rather than emitting an impl that cannot compile.
    let input: TokenStream = quote! {
        #[searchable]
        pub struct Article {
            #[id]
            pub id: uuid::Uuid,
            #[searchable]
            pub title: String,
        }
    };
    let expanded = model_macro(quote! {}, input).to_string();
    assert!(
        !expanded.contains("SearchIndexed for Article"),
        "{expanded}"
    );
}

#[test]
fn already_skips_serialization_with_nested_list_before_skip() {
    // Regression: a nested-list item (`bound(serialize = ...)`, which has no
    // `= value`) previously errored out `parse_nested_meta` mid-attribute, so
    // a later `skip_serializing` in the SAME `#[serde(...)]` was never seen and
    // the macro injected a duplicate `#[serde(skip_serializing)]`.
    let field: syn::Field = syn::parse_quote! {
        #[serde(bound(serialize = "T: Clone"), skip_serializing)]
        pub secret: String
    };
    assert!(
        field_already_skips_serialization(&field),
        "a nested list before `skip_serializing` must not hide the skip"
    );
}

// ── Secret digest fields must be `#[private]` ─────────────────────────

fn digest_model(field_attrs: &TokenStream, ty: &TokenStream) -> String {
    model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #field_attrs
                pub password_digest: #ty,
            }
        },
    )
    .to_string()
}

#[test]
fn unskipped_password_digest_is_a_compile_error_naming_private() {
    let generated = digest_model(&quote! {}, &quote! { autumn_web::auth::PasswordDigest });
    assert!(generated.contains("compile_error"), "{generated}");
    assert!(generated.contains("#[private]"), "{generated}");
    assert!(generated.contains("password_digest"), "{generated}");
}

#[test]
fn unskipped_optional_token_digest_is_a_compile_error() {
    let generated = digest_model(&quote! {}, &quote! { Option<TokenDigest> });
    assert!(generated.contains("compile_error"), "{generated}");
    assert!(generated.contains("TokenDigest"), "{generated}");
}

#[test]
fn private_or_serde_skipped_digest_compiles() {
    for attrs in [
        quote! { #[private] },
        quote! { #[serde(skip_serializing)] },
        quote! { #[serde(skip)] },
    ] {
        let generated = digest_model(&attrs, &quote! { PasswordDigest });
        assert!(!generated.contains("compile_error"), "{generated}");
    }
}

#[test]
fn plain_string_digest_is_not_checked() {
    let generated = digest_model(&quote! {}, &quote! { String });
    assert!(!generated.contains("compile_error"), "{generated}");
}

#[test]
fn write_structs_skip_serializing_secret_digest_fields() {
    let generated = digest_model(&quote! { #[private] }, &quote! { PasswordDigest });
    let new_section = &generated[generated.find("struct NewUser").unwrap()..];
    let new_section = &new_section[..new_section.find('}').unwrap()];
    assert!(
        new_section.contains("skip_serializing"),
        "NewUser must skip the digest on serialize: {new_section}"
    );
    let update_section = &generated[generated.find("struct UpdateUser").unwrap()..];
    let update_section = &update_section[..update_section.find('}').unwrap()];
    assert!(
        update_section.contains("skip_serializing"),
        "UpdateUser must skip the digest on serialize: {update_section}"
    );
}

#[test]
fn private_field_is_redacted_in_debug() {
    let generated = digest_model(&quote! { #[private] }, &quote! { String });
    assert!(generated.contains("\"<private>\""), "{generated}");
    assert!(
        generated.contains("impl :: core :: fmt :: Debug for User"),
        "a model with a `#[private]` column must use the redacting `Debug`: {generated}"
    );
}

#[test]
fn commit_hook_journal_writes_secret_digest_without_serialize() {
    let generated = digest_model(&quote! { #[private] }, &quote! { Option<TokenDigest> });
    assert!(
        generated.contains("__digest . expose_secret ()"),
        "{generated}"
    );
    assert!(
        !generated.contains("Option < TokenDigest > : :: serde :: Serialize"),
        "the journal must not bound a secret digest on `Serialize`: {generated}"
    );
}

#[test]
fn private_field_is_not_a_list_filter_or_sort_key() {
    let generated = digest_model(&quote! { #[private] }, &quote! { String });
    assert!(
        !generated.contains("\"password_digest\" =>"),
        "a `#[private]` column must not be a filter key: {generated}"
    );
    assert!(
        !generated.contains("Some (\"password_digest\") => match __dir"),
        "a `#[private]` column must not be a sort key: {generated}"
    );
    let public = digest_model(&quote! {}, &quote! { String });
    assert!(public.contains("\"password_digest\" =>"), "{public}");
    assert!(
        public.contains("Some (\"password_digest\") => match __dir"),
        "{public}"
    );
}

// ── #1374: `#[private]` hides a column from JSON serialization ─────────

#[test]
fn private_attr_filtered_from_user_attrs() {
    // The raw `#[private]` marker must not leak onto the generated Diesel
    // query struct — Diesel doesn't understand it.
    let field: syn::Field = syn::parse_quote! {
        #[private]
        pub password_hash: String
    };
    let attrs = user_attrs(&field);
    assert!(
        attrs.iter().all(|a| !a.path().is_ident("private")),
        "`#[private]` must be stripped from the query struct's attrs"
    );
}

#[test]
fn private_field_gets_skip_serializing_in_query_struct() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                pub email: String,
                #[private]
                pub password_hash: String,
            }
        },
    );
    let generated = output.to_string();
    // The generated model struct field for `password_hash` must carry
    // `#[serde(skip_serializing)]` so it never appears in JSON output,
    // while `email` (public) must not be skipped.
    assert!(
        generated.contains("skip_serializing"),
        "a `#[private]` field must emit `#[serde(skip_serializing)]`: {generated}"
    );
    // The field is still a real, queryable Rust field on the struct.
    assert!(
        generated.contains("pub password_hash : String"),
        "the `#[private]` column must remain a normal queryable field: {generated}"
    );
}

#[test]
fn private_field_still_writable_on_new_struct() {
    // AC: write/deserialize path unaffected — the NewUser struct must still
    // bind `password_hash` so a client can set (but never read back) it.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                pub email: String,
                #[private]
                pub password_hash: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("struct NewUser"),
        "NewUser must be generated: {generated}"
    );
    // NewUser must contain the password_hash field (write path intact) and
    // must NOT skip it on the write struct.
    let new_start = generated.find("struct NewUser").unwrap();
    let new_section = &generated[new_start..new_start + 400];
    assert!(
        new_section.contains("password_hash"),
        "NewUser must still bind the `#[private]` column for writes: {new_section}"
    );
}

#[test]
fn encrypted_field_is_private_in_json_by_default() {
    // AC: `#[encrypted]` fields are `#[private]` in JSON by default —
    // plaintext (held in Rust) / ciphertext must never leak to the API.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Account {
                #[id]
                pub id: i64,
                #[encrypted]
                pub ssn: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("skip_serializing"),
        "an `#[encrypted]` field must be skipped from Serialize by default: {generated}"
    );
}

/// Removes the `Patch::is_unchanged` skip from `generated`. Every `UpdateX`
/// has it. These tests look for other skips.
fn without_patch_skip(generated: &str) -> String {
    generated.replace(
        "# [serde (default , skip_serializing_if = \"::autumn_web::hooks::Patch::is_unchanged\")]",
        "",
    )
}

#[test]
fn encrypted_admin_visible_field_is_serialized() {
    // AC: opt-in exposure mirrors the existing `admin_visible` pattern —
    // an `#[encrypted(admin_visible)]` field opts back into serialization.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Account {
                #[id]
                pub id: i64,
                #[encrypted(admin_visible)]
                pub tier: String,
            }
        },
    );
    let generated = without_patch_skip(&output.to_string());
    // With only an admin_visible encrypted field and no `#[private]` field,
    // there must be no skip_serializing injected by our logic.
    assert!(
        !generated.contains("skip_serializing"),
        "`admin_visible` encrypted field must remain serialized: {generated}"
    );
}

#[test]
fn public_field_is_not_skipped() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Widget {
                #[id]
                pub id: i64,
                pub name: String,
            }
        },
    );
    let generated = without_patch_skip(&output.to_string());
    assert!(
        !generated.contains("skip_serializing"),
        "a model with no private/encrypted fields must not skip anything: {generated}"
    );
}

// ── #1379: `#[normalize]` canonicalizes String columns ────────────────

#[test]
fn normalize_attr_filtered_from_user_attrs() {
    let field: syn::Field = syn::parse_quote! {
        #[normalize(trim, downcase)]
        pub email: String
    };
    let attrs = user_attrs(&field);
    assert!(
        attrs.iter().all(|a| !a.path().is_ident("normalize")),
        "`#[normalize]` must be stripped from the query struct's attrs"
    );
}

#[test]
fn parse_field_normalize_reads_builtins_left_to_right() {
    let field: syn::Field = syn::parse_quote! {
        #[normalize(trim, downcase, squish, upcase)]
        pub email: String
    };
    let ops = parse_field_normalize(&field).unwrap();
    assert_eq!(ops.len(), 4);
    assert!(matches!(ops[0], Normalizer::Trim));
    assert!(matches!(ops[1], Normalizer::Downcase));
    assert!(matches!(ops[2], Normalizer::Squish));
    assert!(matches!(ops[3], Normalizer::Upcase));
}

#[test]
fn parse_field_normalize_reads_with_escape_hatch() {
    let field: syn::Field = syn::parse_quote! {
        #[normalize(trim, with = my_crate::canonicalize)]
        pub slug: String
    };
    let ops = parse_field_normalize(&field).unwrap();
    assert_eq!(ops.len(), 2);
    assert!(matches!(ops[0], Normalizer::Trim));
    assert!(matches!(ops[1], Normalizer::With(_)));
}

#[test]
fn normalize_without_normalizers_is_rejected() {
    // `Vec<Normalizer>` isn't `Debug`, so `unwrap_err` won't compile; assert
    // on the error message via an explicit match instead.
    let err_msg = |field: &syn::Field| match parse_field_normalize(field) {
        Ok(_) => panic!("expected `#[normalize]` to error"),
        Err(e) => e.to_string(),
    };

    // Bare `#[normalize]` must error rather than register a no-op.
    let bare: syn::Field = syn::parse_quote! {
        #[normalize]
        pub email: String
    };
    assert!(
        err_msg(&bare).contains("requires at least one normalizer"),
        "bare `#[normalize]` must error"
    );

    // Empty `#[normalize()]` is likewise a silent identity no-op — reject it
    // with the same diagnostic instead of registering a do-nothing chain.
    let empty: syn::Field = syn::parse_quote! {
        #[normalize()]
        pub email: String
    };
    assert!(
        err_msg(&empty).contains("requires at least one normalizer"),
        "empty `#[normalize()]` must error"
    );
}

#[test]
fn normalize_non_string_field_is_rejected() {
    // AC7: clear compile error on non-String, mirroring `#[encrypted]`.
    let field: syn::Field = syn::parse_quote! {
        #[normalize(trim)]
        pub age: i64
    };
    let err = validate_normalize_field(&field).unwrap_err();
    assert!(
        err.to_string().contains("String"),
        "error must mention String: {err}"
    );

    // `Option<String>` is also rejected in this slice.
    let field: syn::Field = syn::parse_quote! {
        #[normalize(trim)]
        pub nickname: Option<String>
    };
    assert!(validate_normalize_field(&field).is_err());
}

#[test]
fn normalize_generates_normalize_and_lookup_impls() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #[normalize(trim, downcase)]
                pub email: String,
            }
        },
    );
    let generated = output.to_string();
    // Normalize impl for the insert struct (write path).
    assert!(
        generated.contains("impl :: autumn_web :: normalize :: Normalize for NewUser"),
        "must generate `impl Normalize for NewUser`: {generated}"
    );
    // NormalizedModel impl for finder-argument normalization.
    assert!(
        generated.contains("impl :: autumn_web :: normalize :: NormalizedModel for User"),
        "must generate `impl NormalizedModel for User`: {generated}"
    );
    // The lookup match must key on the serialized column name.
    assert!(
        generated.contains("\"email\""),
        "normalize_lookup must match the `email` column: {generated}"
    );
    // The builtin normalizers must be referenced.
    assert!(
        generated.contains("normalize :: trim") && generated.contains("normalize :: downcase"),
        "must chain the trim+downcase builtins: {generated}"
    );
}

#[test]
fn normalize_impl_for_new_is_unconditional_and_noop_is_marked() {
    // #2692: every `New*` implements `Normalize`, so a `T: Normalize`
    // bound accepts it. With no `#[normalize]` columns the impl is a
    // no-op, and the `NormalizeNoop` marker tells the repository probe to
    // skip the clone (#2634).
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                pub name: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("normalize :: Normalize for NewUser"),
        "must generate `impl Normalize for NewUser`: {generated}"
    );
    assert!(
        generated.contains("normalize :: NormalizeNoop for NewUser"),
        "must mark the no-op `NewUser` impl with `NormalizeNoop`: {generated}"
    );
    assert!(
        generated.contains("normalize :: Normalize for User"),
        "must keep `impl Normalize for User` (read model): {generated}"
    );
    assert!(
        generated.contains("normalize :: NormalizedModel for User"),
        "must keep `impl NormalizedModel for User`: {generated}"
    );
}

#[test]
fn normalize_noop_marker_is_absent_when_new_has_normalize_columns() {
    // #2692: the marker skips normalization on insert. A `New*` with a
    // `#[normalize]` column must not get it.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #[normalize(trim)]
                pub email: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("normalize :: Normalize for NewUser"),
        "must generate `impl Normalize for NewUser`: {generated}"
    );
    assert!(
        !generated.contains("NormalizeNoop"),
        "must not mark a normalizing `NewUser` as no-op: {generated}"
    );
}

#[test]
fn normalize_noop_marker_when_normalize_column_is_not_in_new() {
    // #2692: a `#[default]` column is not in `NewUser`. `NewUser` has
    // nothing to normalize, so it gets the marker. `User` still
    // normalizes the column.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #[default]
                #[normalize(trim)]
                pub email: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("normalize :: NormalizeNoop for NewUser"),
        "must mark `NewUser` as no-op: {generated}"
    );
    let user_impl = generated
        .split("normalize :: Normalize for User")
        .nth(1)
        .expect("must generate `impl Normalize for User`");
    let user_body = user_impl.split("impl").next().unwrap_or_default();
    assert!(
        user_body.contains("normalize :: trim"),
        "`User` must still trim the column: {user_body}"
    );
}

#[test]
fn update_model_drops_non_declarative_validators_but_new_model_keeps_them() {
    // #1719: `Patch<T>` implements validator's per-field declarative traits
    // (length/email/…) but NOT `custom`/`must_match`/`nested`/etc. The
    // `UpdateModel` fields must therefore drop the non-declarative validators
    // (or they'd fail to compile), while the `NewModel` keeps every validator.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #[validate(length(min = 1), custom(function = "v"))]
                pub name: String,
            }
        },
    );
    let generated = output.to_string();

    // Slice the `NewUser` struct body (up to its closing brace).
    let new_start = generated
        .find("struct NewUser")
        .expect("NewUser struct must be generated");
    let new_end = new_start
        + generated[new_start..]
            .find('}')
            .expect("NewUser struct must close");
    let new_section = &generated[new_start..new_end];
    assert!(
        new_section.contains("length"),
        "NewUser must keep the `length` validator: {new_section}"
    );
    assert!(
        new_section.contains("custom"),
        "NewUser must keep the `custom` validator: {new_section}"
    );

    // Slice the `UpdateUser` struct body (up to its closing brace).
    let upd_start = generated
        .find("struct UpdateUser")
        .expect("UpdateUser struct must be generated");
    let upd_end = upd_start
        + generated[upd_start..]
            .find('}')
            .expect("UpdateUser struct must close");
    let upd_section = &generated[upd_start..upd_end];
    assert!(
        upd_section.contains("length"),
        "UpdateUser must keep the declarative `length` validator: {upd_section}"
    );
    assert!(
        !upd_section.contains("custom"),
        "UpdateUser must NOT carry the non-declarative `custom` validator: {upd_section}"
    );
}

#[test]
fn read_model_keeps_full_validator_set_and_from_patch_validates_merged_model() {
    // #1778: the read model retains EVERY `#[validate(...)]` rule (including
    // the ones dropped from the `Patch<T>` update fields, e.g. `custom`) and
    // derives `validator::Validate`, so `from_patch` can validate the
    // effective merged model (existing row ∪ patch) on the update path.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #[validate(length(min = 1), custom(function = "v"))]
                pub name: String,
            }
        },
    );
    let generated = output.to_string();

    // Slice the read-model `struct User` body (first occurrence, before
    // `NewUser`/`UpdateUser`/`UserChangeset`).
    let read_start = generated
        .find("struct User")
        .expect("read model struct must be generated");
    let read_end = read_start
        + generated[read_start..]
            .find('}')
            .expect("read model struct must close");
    let read_section = &generated[read_start..read_end];
    assert!(
        read_section.contains("length") && read_section.contains("custom"),
        "read model must keep the FULL validator set (incl. `custom`, which the \
             Patch<T> update fields drop) so the merged model can enforce it: {read_section}"
    );

    // The read model now derives `Validate` too, so the derive appears three
    // times (read model + NewUser + UpdateUser) rather than twice.
    let derive_count = generated.matches("validator :: Validate").count();
    assert_eq!(
        derive_count, 3,
        "read model, NewModel, and UpdateModel must each derive `validator::Validate`: {generated}"
    );

    // `from_patch` validates the merged concrete model via the autoref
    // `MaybeValidate` specialization (same 422 mapping as create).
    assert!(
        generated.contains("from_patch") && generated.contains("autumn_maybe_validate"),
        "from_patch must validate the merged model via autumn_maybe_validate: {generated}"
    );
}

#[test]
fn read_model_without_validation_does_not_derive_validate_or_validate_on_merge() {
    // Symmetric guard: a model with no `#[validate(...)]` rules must NOT gain
    // a `Validate` derive on the read model nor a merged-model check in
    // `from_patch` — the autoref no-op is only paid for by validated models.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Plain {
                #[id]
                pub id: i64,
                pub name: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        !generated.contains("validator :: Validate"),
        "an unvalidated model must not derive `validator::Validate`: {generated}"
    );
    assert!(
        !generated.contains("autumn_maybe_validate"),
        "an unvalidated model's from_patch must not emit a merged-model check: {generated}"
    );
}

#[test]
fn update_model_drops_every_non_patch_validator_but_new_model_keeps_them() {
    // #1751 (the residual tail of #1742/#1719): lock in that the full
    // `NON_PATCH_VALIDATORS` denylist, not just `custom`, is stripped from the
    // generated `UpdateModel` `Patch<T>` fields while `NewModel` keeps every one.
    // These are enforced on create only and are genuinely unfixable on the PATCH
    // path without the merged-model redesign:
    //   * `must_match` and `nested` are cross-field or struct-level, and no
    //     single-field `Patch<T>` trait exists for them. `nested` also carries a
    //     separate, `Patch<T>`-independent `ValidateExt` hazard even where it does
    //     compile — see `NON_PATCH_VALIDATORS`'s doc comment — but that is
    //     orthogonal to this token-level test.
    //   * `credit_card` (`ValidateCreditCard`) and `non_control_character`
    //     (`ValidateNonControlCharacter`) are not exported under this workspace's
    //     `validator` feature set, so no `Patch<T>` impl can be written without
    //     enabling new features.
    // This is pure token-level filtering — `model_macro` does not compile its
    // output — so the combination need not be semantically valid; only that each
    // validator ident is dropped from the patch struct.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Signup {
                #[id]
                pub id: i64,
                #[validate(
                    length(min = 1),
                    must_match(other = "confirm"),
                    nested,
                    credit_card,
                    non_control_character
                )]
                pub password: String,
                pub confirm: String,
            }
        },
    );
    let generated = output.to_string();

    // Slice the `NewSignup` struct body (up to its closing brace).
    let new_start = generated
        .find("struct NewSignup")
        .expect("NewSignup struct must be generated");
    let new_end = new_start
        + generated[new_start..]
            .find('}')
            .expect("NewSignup struct must close");
    let new_section = &generated[new_start..new_end];
    for kept in [
        "length",
        "must_match",
        "nested",
        "credit_card",
        "non_control_character",
    ] {
        assert!(
            new_section.contains(kept),
            "NewSignup must keep the `{kept}` validator (enforced on create): {new_section}"
        );
    }

    // Slice the `UpdateSignup` struct body (up to its closing brace).
    let upd_start = generated
        .find("struct UpdateSignup")
        .expect("UpdateSignup struct must be generated");
    let upd_end = upd_start
        + generated[upd_start..]
            .find('}')
            .expect("UpdateSignup struct must close");
    let upd_section = &generated[upd_start..upd_end];
    // The lone declarative validator is retained on the patch field.
    assert!(
        upd_section.contains("length"),
        "UpdateSignup must keep the declarative `length` validator: {upd_section}"
    );
    // Every non-declarative validator is stripped from the patch field.
    for dropped in [
        "must_match",
        "nested",
        "credit_card",
        "non_control_character",
    ] {
        assert!(
            !upd_section.contains(dropped),
            "UpdateSignup must NOT carry the non-Patch `{dropped}` validator \
                 (would break UpdateModel compilation / has no Patch<T> impl): {upd_section}"
        );
    }
}

#[test]
fn update_model_drops_does_not_contain_but_new_model_keeps_it() {
    // #1719 follow-up: `does_not_contain` reaches `Patch<T>` through
    // validator's blanket `impl<T: ValidateContains> ValidateDoesNotContain`,
    // which computes `!validate_contains(...)`. Our `ValidateContains for
    // Patch<T>` returns `true` for an absent field (so `contains` passes),
    // which inverts to `false` for `does_not_contain` — an OMITTED patch
    // field would then spuriously fail with 422. So `does_not_contain` must
    // be dropped from the `UpdateModel` `Patch<T>` fields (enforced on create
    // via `NewModel` only), while `contains`/`length` must be RETAINED.
    //
    // #1751: a hand-written `ValidateDoesNotContain for Patch<T>` (which would
    // let us keep it with correct skip semantics) is impossible — it collides
    // with validator's blanket `impl<T: ValidateContains> ValidateDoesNotContain
    // for T` (E0119: `Patch<T>` already impls `ValidateContains`). So the
    // create-only filtering below is a genuine coherence wall, not a stopgap.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Doc {
                #[id]
                pub id: i64,
                #[validate(length(min = 1), contains(pattern = "ok"), does_not_contain(pattern = "bad"))]
                pub name: String,
            }
        },
    );
    let generated = output.to_string();

    // Slice the `NewDoc` struct body (up to its closing brace).
    let new_start = generated
        .find("struct NewDoc")
        .expect("NewDoc struct must be generated");
    let new_end = new_start
        + generated[new_start..]
            .find('}')
            .expect("NewDoc struct must close");
    let new_section = &generated[new_start..new_end];
    assert!(
        new_section.contains("does_not_contain"),
        "NewDoc must keep the `does_not_contain` validator: {new_section}"
    );
    assert!(
        new_section.contains("contains"),
        "NewDoc must keep the `contains` validator: {new_section}"
    );
    assert!(
        new_section.contains("length"),
        "NewDoc must keep the `length` validator: {new_section}"
    );

    // Slice the `UpdateDoc` struct body (up to its closing brace).
    let upd_start = generated
        .find("struct UpdateDoc")
        .expect("UpdateDoc struct must be generated");
    let upd_end = upd_start
        + generated[upd_start..]
            .find('}')
            .expect("UpdateDoc struct must close");
    let upd_section = &generated[upd_start..upd_end];
    assert!(
        !upd_section.contains("does_not_contain"),
        "UpdateDoc must NOT carry `does_not_contain` (inverts the Patch skip \
             value into a spurious 422 for omitted fields): {upd_section}"
    );
    // Not over-filtered: `contains` and `length` are still valid on Patch<T>.
    assert!(
        upd_section.contains("contains"),
        "UpdateDoc must keep the declarative `contains` validator: {upd_section}"
    );
    assert!(
        upd_section.contains("length"),
        "UpdateDoc must keep the declarative `length` validator: {upd_section}"
    );
}

#[test]
fn update_model_retains_required_on_patch_fields() {
    // #1719 / Codex P2: `required` MUST propagate to the `UpdateModel`
    // `Patch<Option<T>>` fields. A PATCH/PUT sending explicit JSON `null`
    // deserializes to `Patch::Clear`; if `required` were dropped the update
    // would silently write SQL `NULL`, violating the model's `required`
    // contract (create still rejects `None`). The tri-state
    // `impl ValidateRequired for Patch<T>` (crates/autumn-web/src/hooks.rs) enforces it:
    // `Unchanged` skips, `Clear`/`Set(None)` fail (422). So both `NewUser`
    // and `UpdateUser` must carry `required`.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #[validate(required)]
                pub nickname: Option<String>,
            }
        },
    );
    let generated = output.to_string();

    // Slice the `NewUser` struct body (up to its closing brace).
    let new_start = generated
        .find("struct NewUser")
        .expect("NewUser struct must be generated");
    let new_end = new_start
        + generated[new_start..]
            .find('}')
            .expect("NewUser struct must close");
    let new_section = &generated[new_start..new_end];
    assert!(
        new_section.contains("required"),
        "NewUser must keep the `required` validator: {new_section}"
    );

    // Slice the `UpdateUser` struct body (up to its closing brace).
    let upd_start = generated
        .find("struct UpdateUser")
        .expect("UpdateUser struct must be generated");
    let upd_end = upd_start
        + generated[upd_start..]
            .find('}')
            .expect("UpdateUser struct must close");
    let upd_section = &generated[upd_start..upd_end];
    assert!(
        upd_section.contains("required"),
        "UpdateUser must RETAIN the `required` validator so a PATCH sending \
             `null` (Patch::Clear) is rejected with 422: {upd_section}"
    );
}

#[test]
fn update_model_drops_ip_only_on_option_fields_new_model_keeps_all() {
    // #1719 / Codex P2: `validator` provides no `impl ValidateIp for Option<T>`,
    // only the `impl<T: ToString> ValidateIp for T` blanket, so
    // `Patch<Option<String>>: ValidateIp` is unsatisfied and the generated
    // `UpdateModel` would fail to compile for an `Option<String>` field carrying
    // `#[validate(ip)]`. So `ip` is dropped from the patch fields only when the
    // field is `Option<…>`, while:
    //   * `ip` is kept on a non-`Option` field, where `Patch<String>: ValidateIp`
    //     holds via the `ToString` blanket,
    //   * `length` is kept on the `Option` field, since validator ships an
    //     `Option<T>` impl and it must not be over-filtered,
    //   * every validator is kept on `NewModel`, whose derive unwraps `Option`.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Server {
                #[id]
                pub id: i64,
                #[validate(ip, length(min = 1))]
                pub ip: Option<String>,
                #[validate(ip)]
                pub ip2: String,
                #[validate(length(min = 1))]
                pub name: Option<String>,
            }
        },
    );
    let generated = output.to_string();

    // Slice the `NewServer` struct body (up to its closing brace).
    let new_start = generated
        .find("struct NewServer")
        .expect("NewServer struct must be generated");
    let new_end = new_start
        + generated[new_start..]
            .find('}')
            .expect("NewServer struct must close");
    let new_section = &generated[new_start..new_end];
    // NewServer keeps `ip` on BOTH ip fields (the derive unwraps Option):
    // the combined attr on the Option field and the bare attr on ip2.
    assert!(
        new_section.contains("validate (ip , length"),
        "NewServer must keep the `ip` (and `length`) validator on the \
             Option<String> field: {new_section}"
    );
    assert!(
        new_section.contains("validate (ip)"),
        "NewServer must keep the `ip` validator on the non-Option field: {new_section}"
    );

    // Slice the `UpdateServer` struct body (up to its closing brace).
    let upd_start = generated
        .find("struct UpdateServer")
        .expect("UpdateServer struct must be generated");
    let upd_end = upd_start
        + generated[upd_start..]
            .find('}')
            .expect("UpdateServer struct must close");
    let upd_section = &generated[upd_start..upd_end];

    // A `#[validate(ip)]` attr renders as `validate (ip)`; the pre-fix
    // combined attr on the Option field would render `validate (ip ,
    // length (min = 1))`. After the fix, the ONLY surviving `ip` validator
    // in UpdateServer is the non-Option `ip2` field, so `validate (ip`
    // must appear exactly once.
    assert_eq!(
        upd_section.matches("validate (ip").count(),
        1,
        "UpdateServer must retain `ip` on ONLY the non-Option `ip2` field \
             (the Option<String> `ip` field must drop it — no `impl ValidateIp \
             for Option<T>`): {upd_section}"
    );
    // The retained one is exactly `validate (ip)` (bare), i.e. ip2's attr.
    assert!(
        upd_section.contains("validate (ip)"),
        "UpdateServer's non-Option `ip2` field must RETAIN the `ip` \
             validator (Patch<String>: ValidateIp holds via the ToString \
             blanket): {upd_section}"
    );
    // The Option `ip` field's combined attr must NOT survive with `ip`.
    assert!(
        !upd_section.contains("validate (ip ,"),
        "UpdateServer's Option<String> `ip` field must DROP the `ip` \
             validator: {upd_section}"
    );
    // `length` on the Option fields must NOT be over-filtered (validator
    // ships an `Option<T>` impl for it): both the `ip` field's leftover
    // `length` and the `name` field's `length` remain.
    assert_eq!(
        upd_section.matches("length (min = 1)").count(),
        2,
        "UpdateServer must KEEP `length` on both Option fields (`ip` \
             leftover after dropping ip, and `name`): {upd_section}"
    );
}

#[test]
fn normalize_runs_in_from_patch_update_path() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #[normalize(trim, downcase)]
                pub email: String,
            }
        },
    );
    let generated = output.to_string();
    let fp = generated
        .find("fn from_patch")
        .expect("from_patch must be generated");
    let section = &generated[fp..fp + 1200];
    assert!(
        section.contains("normalize"),
        "from_patch (update path) must normalize the draft: {section}"
    );
}

#[test]
fn model_without_normalize_still_impls_normalized_model() {
    // Every model impls NormalizedModel (empty) so the generic finder call
    // compiles uniformly.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Widget {
                #[id]
                pub id: i64,
                pub name: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("impl :: autumn_web :: normalize :: NormalizedModel for Widget"),
        "every model must impl NormalizedModel: {generated}"
    );
}

#[test]
fn normalize_lookup_keys_on_rust_field_name_not_serde_rename() {
    // #1379 regression: the derived `#[repository]` finder passes the Rust
    // field name (the diesel column) to `normalize_lookup`, so the match
    // arms must be keyed by that Rust name — not the serde-serialized name.
    // Under a struct-level `#[serde(rename_all = "camelCase")]` a multi-word
    // column (`display_name`) serializes to `displayName`; keying the arm on
    // the serde name would make the finder's Rust-name lookup fall through to
    // `None` and silently skip normalization of the argument.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            #[serde(rename_all = "camelCase")]
            pub struct User {
                #[id]
                pub id: i64,
                #[normalize(trim, downcase)]
                pub display_name: String,
            }
        },
    );
    let generated = output.to_string();
    let fp = generated
        .find("fn normalize_lookup")
        .expect("normalize_lookup must be generated");
    let end = (fp + 600).min(generated.len());
    let section = &generated[fp..end];
    assert!(
        section.contains("\"display_name\""),
        "normalize_lookup arm must key on the Rust field name `display_name`: {section}"
    );
    assert!(
        !section.contains("\"displayName\""),
        "normalize_lookup arm must NOT key on the serde-renamed name `displayName`: {section}"
    );
}

#[test]
fn lock_version_filtered_from_user_attrs() {
    let field: syn::Field = syn::parse_quote! {
        #[lock_version]
        pub version: i32
    };
    let attrs = user_attrs(&field);
    // The lock_version attribute must not leak onto the generated Diesel
    // struct — Diesel doesn't know about it and would emit a warning/error.
    assert!(attrs.is_empty());
}

// --- Declarative-schema markers (#1975, slice 3.5) -------------------
// Acceptance-only: the `#[model]` macro must ACCEPT `#[model(managed)]`
// and the `#[unique]` / `#[references(...)]` field markers, validate their
// shapes, strip them from generated code, and change NO codegen behavior.

#[test]
fn model_managed_arg_accepted_by_parse_attr_args() {
    let args = parse_attr_args(quote! { managed }).expect("`managed` must parse");
    assert!(
        args.managed,
        "`#[model(managed)]` must set the managed flag"
    );
    assert!(args.table.is_none());
}

#[test]
fn model_invalid_table_reports_an_error_instead_of_panicking() {
    for table in [
        "order-items",
        "",
        "123",
        " orders",
        "r#type",
        "orders/*comment*/",
    ] {
        let generated = model_macro(
            quote! { table = #table },
            quote! { pub struct Order { #[id] pub id: i64 } },
        )
        .to_string();
        assert!(generated.contains("compile_error"), "table: {table:?}");
        assert!(generated.contains("`table` must be a valid Rust identifier"));
    }
}

#[test]
fn model_managed_and_table_accepted_together() {
    let args =
        parse_attr_args(quote! { table = "accounts", managed }).expect("both args must parse");
    assert!(args.managed);
    assert_eq!(args.table.as_deref(), Some("accounts"));
}

#[test]
fn model_managed_with_value_rejected() {
    let err =
        parse_attr_args(quote! { managed = true }).expect_err("`managed = ...` must be rejected");
    assert!(
        err.to_string().contains("`managed` takes no value"),
        "unexpected message: {err}"
    );
}

#[test]
fn model_schema_arg_names_a_postgres_schema() {
    let args = parse_attr_args(quote! { table = "campaigns", schema = "marketing" })
        .expect("`schema` must parse");
    assert_eq!(args.schema.as_deref(), Some("marketing"));
    assert!(!args.managed);
}

#[test]
fn model_schema_managed_stays_the_adoption_marker() {
    let args = parse_attr_args(quote! { schema = "managed" }).expect("legacy form parses");
    assert!(args.managed);
    assert!(args.schema.is_none());
}

#[test]
fn model_schema_must_be_a_plain_identifier() {
    for bad in ["", "Mar keting", "a.b", "1abc", "a\"b", "order"] {
        let err = parse_attr_args(quote! { schema = #bad })
            .expect_err("a non-identifier schema must error");
        assert!(
            err.to_string().contains("`schema` must be"),
            "unexpected message for {bad:?}: {err}"
        );
    }
}

#[test]
fn model_schema_does_not_change_the_table_ident() {
    // The `table!` module keeps its bare name; the schema is tooling-only.
    let args = parse_attr_args(quote! { schema = "marketing" }).expect("parses");
    assert!(args.table.is_none());
}

#[test]
fn model_unknown_arg_still_rejected() {
    let err = parse_attr_args(quote! { bogus }).expect_err("an unknown `#[model]` arg must error");
    assert!(
        err.to_string()
            .contains("unsupported `#[model(...)]` argument"),
        "unexpected message: {err}"
    );
}

#[test]
fn empty_model_args_default() {
    let args = parse_attr_args(TokenStream::new()).expect("empty args must parse");
    assert!(!args.managed);
    assert!(args.table.is_none());
}

#[test]
fn unique_and_references_filtered_from_user_attrs() {
    let field: syn::Field = syn::parse_quote! {
        #[unique]
        #[references(table = "accounts")]
        pub account_id: i64
    };
    let attrs = user_attrs(&field);
    // Neither marker may leak onto the generated Diesel query struct.
    assert!(
        attrs.is_empty(),
        "`#[unique]` / `#[references]` must be stripped: {attrs:?}",
        attrs = attrs
            .iter()
            .map(|a| quote!(#a).to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn bare_unique_and_references_pass_validation() {
    let field: syn::Field = syn::parse_quote! {
        #[unique]
        #[references]
        pub account_id: i64
    };
    validate_field_schema_markers(&field).expect("bare markers must validate");

    let explicit: syn::Field = syn::parse_quote! {
        #[references(table = "accounts")]
        pub account_id: i64
    };
    validate_field_schema_markers(&explicit).expect("explicit references must validate");
}

#[test]
fn unique_with_args_rejected() {
    let field: syn::Field = syn::parse_quote! {
        #[unique(x)]
        pub account_id: i64
    };
    let err = validate_field_schema_markers(&field).expect_err("`#[unique(...)]` must be rejected");
    assert!(
        err.to_string().contains("`#[unique]` takes no arguments"),
        "unexpected message: {err}"
    );
}

#[test]
fn references_with_bad_key_rejected() {
    let field: syn::Field = syn::parse_quote! {
        #[references(bogus = "x")]
        pub account_id: i64
    };
    let err = validate_field_schema_markers(&field)
        .expect_err("`#[references(bogus = ...)]` must be rejected");
    assert!(
        err.to_string()
            .contains("unsupported `#[references(...)]` argument"),
        "unexpected message: {err}"
    );
}

#[test]
fn references_actions_pass_validation() {
    let field: syn::Field = syn::parse_quote! {
        #[references(table = "accounts", on_delete = "cascade", on_update = "restrict")]
        pub account_id: i64
    };
    validate_field_schema_markers(&field).expect("actions must validate");

    let nullable: syn::Field = syn::parse_quote! {
        #[references(on_delete = "set_null")]
        pub account_id: Option<i64>
    };
    validate_field_schema_markers(&nullable).expect("`set_null` on `Option` must validate");
}

#[test]
fn references_unknown_action_rejected() {
    let field: syn::Field = syn::parse_quote! {
        #[references(on_delete = "casade")]
        pub account_id: i64
    };
    let err = validate_field_schema_markers(&field).expect_err("a typo must be rejected");
    assert!(
        err.to_string()
            .contains("unknown foreign-key action `casade`"),
        "unexpected message: {err}"
    );
}

#[test]
fn references_set_null_or_set_default_on_required_field_rejected() {
    // The column has no default, so `SET DEFAULT` also writes NULL.
    for action in ["set_null", "set_default"] {
        let field: syn::Field = syn::parse_quote! {
            #[references(on_update = #action)]
            pub account_id: i64
        };
        let err = validate_field_schema_markers(&field)
            .expect_err("a NULL-writing action on a required field must be rejected");
        assert!(
            err.to_string()
                .contains(&format!("`{action}` needs an `Option<_>` field")),
            "unexpected message: {err}"
        );
    }
}

#[test]
fn references_action_values_match_schema_core() {
    assert_eq!(
        REFERENCES_ACTION_VALUES,
        autumn_schema_core::FOREIGN_KEY_ACTION_ATTR_VALUES
    );
}

#[test]
fn model_managed_with_paren_args_rejected() {
    // `#[model(managed(foo))]` (parenthesized) must produce our clear
    // message, not a generic `syn` "expected identifier" parser error.
    let err =
        parse_attr_args(quote! { managed(foo) }).expect_err("`managed(...)` must be rejected");
    assert!(
        err.to_string().contains("`managed` takes no value"),
        "unexpected message: {err}"
    );
}

#[test]
fn references_namevalue_rejected() {
    // `#[references = "accounts"]` (name-value) must produce our clear
    // message, not a generic `parse_nested_meta` "expected attribute list"
    // error.
    let field: syn::Field = syn::parse_quote! {
        #[references = "accounts"]
        pub account_id: i64
    };
    let err = validate_field_schema_markers(&field)
        .expect_err("`#[references = \"...\"]` must be rejected");
    assert!(
        err.to_string()
            .contains("`#[references]` must be a bare attribute"),
        "unexpected message: {err}"
    );
}

#[test]
fn unique_namevalue_rejected() {
    // `#[unique = "x"]` (name-value) is already covered by the existing
    // Path-only check; assert it yields the clear message rather than a
    // generic parser error.
    let field: syn::Field = syn::parse_quote! {
        #[unique = "x"]
        pub account_id: i64
    };
    let err =
        validate_field_schema_markers(&field).expect_err("`#[unique = \"x\"]` must be rejected");
    assert!(
        err.to_string().contains("`#[unique]` takes no arguments"),
        "unexpected message: {err}"
    );
}

#[test]
fn schema_markers_do_not_change_codegen() {
    // The generated output for a model that USES the markers must be
    // identical (modulo the stripped marker attrs) to the same model
    // WITHOUT them — i.e. the markers contribute nothing to codegen.
    let with_markers = model_macro(
        quote! { managed },
        quote! {
            pub struct Membership {
                #[id]
                pub id: i64,
                #[unique]
                #[references(table = "accounts")]
                pub account_id: i64,
            }
        },
    )
    .to_string();
    let without_markers = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Membership {
                #[id]
                pub id: i64,
                pub account_id: i64,
            }
        },
    )
    .to_string();
    assert_eq!(
        with_markers, without_markers,
        "schema markers must not alter generated code"
    );
}

#[test]
fn renamed_from_with_one_snake_case_name_passes() {
    let field: syn::Field = syn::parse_quote! {
        #[renamed_from("title")]
        pub headline: String
    };
    validate_field_schema_markers(&field).expect("a valid hint must pass");
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[renamed_from("articles")])];
    validate_model_renamed_from(&attrs).expect("a valid table hint must pass");
}

#[test]
fn malformed_renamed_from_is_rejected() {
    let bad: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[renamed_from]),
        syn::parse_quote!(#[renamed_from = "title"]),
        syn::parse_quote!(#[renamed_from(title)]),
        syn::parse_quote!(#[renamed_from("Title")]),
        syn::parse_quote!(#[renamed_from("a b")]),
        syn::parse_quote!(#[renamed_from("a", "b")]),
        syn::parse_quote!(#[renamed_from("")]),
        syn::parse_quote!(#[renamed_from("1a")]),
    ];
    let long = "a".repeat(64);
    let bad: Vec<syn::Attribute> = bad
        .into_iter()
        .chain(std::iter::once(syn::parse_quote!(#[renamed_from(#long)])))
        .collect();
    for attr in bad {
        let shown = quote!(#attr).to_string();
        let field = syn::Field {
            attrs: vec![attr.clone()],
            ..syn::parse_quote! { pub headline: String }
        };
        let err = validate_field_schema_markers(&field)
            .expect_err(&format!("`{shown}` must be rejected on a field"));
        assert!(
            err.to_string().contains("`#[renamed_from(\"old_name\")]`"),
            "unexpected message for `{shown}`: {err}"
        );
        let err = validate_model_renamed_from(&[attr])
            .expect_err(&format!("`{shown}` must be rejected on a model"));
        assert!(
            err.to_string().contains("`#[renamed_from(\"old_name\")]`"),
            "unexpected message for `{shown}`: {err}"
        );
    }
}

#[test]
fn two_renamed_from_on_one_item_are_rejected() {
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[renamed_from("a")]),
        syn::parse_quote!(#[renamed_from("b")]),
    ];
    assert!(validate_model_renamed_from(&attrs).is_err());
    let field = syn::Field {
        attrs,
        ..syn::parse_quote! { pub headline: String }
    };
    assert!(validate_field_schema_markers(&field).is_err());
}

#[test]
fn renamed_from_does_not_change_codegen() {
    let with_hints = model_macro(
        quote! { managed },
        quote! {
            #[renamed_from("old_memberships")]
            pub struct Membership {
                #[id]
                pub id: i64,
                #[renamed_from("account")]
                pub account_id: i64,
            }
        },
    )
    .to_string();
    let without_hints = model_macro(
        quote! { managed },
        quote! {
            pub struct Membership {
                #[id]
                pub id: i64,
                pub account_id: i64,
            }
        },
    )
    .to_string();
    assert_eq!(
        with_hints, without_hints,
        "hints must not alter generated code"
    );
}

#[test]
fn model_commit_hook_codec_includes_serde_skipped_fields() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Account {
                #[id]
                pub id: i64,
                pub email: String,
                #[serde(skip_serializing)]
                pub password_hash: String,
                #[serde(skip)]
                pub reset_token: Option<String>,
            }
        },
    );
    let generated = output.to_string();

    assert!(
        generated.contains("__autumn_commit_hook_to_value")
            && generated.contains("__autumn_commit_hook_from_value"),
        "models must implement the full-fidelity commit hook codec: {generated}"
    );
    assert!(
        generated.contains("\"password_hash\""),
        "commit hook codec must serialize skip_serializing fields: {generated}"
    );
    assert!(
        generated.contains("\"reset_token\""),
        "commit hook codec must serialize skip fields instead of defaulting them: {generated}"
    );
}

#[test]
fn model_commit_hook_codec_writes_time_columns_in_chrono_text() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Stamp {
                #[id]
                pub id: i64,
                pub at: Timestamp,
                pub maybe_at: Option<jiff::Timestamp>,
                pub local: civil::DateTime,
                pub clock: Option<civil::Time>,
                pub day: civil::Date,
                pub label: String,
            }
        },
    )
    .to_string();
    let start = output
        .find("fn __autumn_commit_hook_to_value")
        .expect("the codec is emitted");
    let end = output[start..]
        .find("fn __autumn_ledger_non_finite_column")
        .map_or(output.len(), |offset| start + offset);
    let codec = &output[start..end];
    for field in ["at", "maybe_at", "local", "clock", "day"] {
        let call =
            format!("to_value (:: autumn_web :: time :: compat :: ChronoJson (& self . {field}))");
        assert!(
            codec.contains(&call),
            "`{field}` must go through ChronoJson: {codec}"
        );
    }
    assert!(
        codec.contains("to_value (& self . label)") && codec.contains("to_value (& self . id)"),
        "non-time columns keep their own serde: {codec}"
    );
}

#[test]
fn model_commit_hook_codec_preserves_serde_adapters() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct LedgerEntry {
                #[id]
                pub id: i64,
                #[serde(with = "cents_adapter")]
                pub amount_cents: i64,
                #[serde(
                    serialize_with = "token_adapter::serialize",
                    deserialize_with = "token_adapter::deserialize"
                )]
                pub external_token: String,
            }
        },
    );
    let generated = output.to_string();

    assert!(
        generated.contains("__AutumnCommitHookSerializeField"),
        "commit hook codec must serialize adapted fields through serde field helpers: {generated}"
    );
    assert!(
        generated.contains("__AutumnCommitHookDeserializeField"),
        "commit hook codec must deserialize adapted fields through serde field helpers: {generated}"
    );
    assert!(
        generated.contains("with = \"cents_adapter\""),
        "commit hook codec must preserve serde with adapters: {generated}"
    );
    assert!(
        generated.contains("serialize_with = \"token_adapter::serialize\""),
        "commit hook codec must preserve serialize_with adapters: {generated}"
    );
    assert!(
        generated.contains("deserialize_with = \"token_adapter::deserialize\""),
        "commit hook codec must preserve deserialize_with adapters: {generated}"
    );
}

// ── Existing tests ────────────────────────────────────────────────────

#[test]
fn model_commit_hook_codec_defaults_missing_compatible_fields() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Account {
                #[id]
                pub id: i64,
                pub reset_token: Option<String>,
                #[serde(default = "default_reset_token")]
                pub special_token: Option<String>,
                #[serde(default)]
                pub display_name: String,
                #[serde(default = "default_status")]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();

    assert!(
        generated.contains(":: core :: option :: Option :: None"),
        "missing Option fields in old durable payloads should default to None: {generated}"
    );
    assert!(
        generated.contains(":: core :: default :: Default :: default ()"),
        "missing #[serde(default)] fields in old durable payloads should use Default::default(): {generated}"
    );
    assert!(
        generated.contains("default_status ()"),
        "missing #[serde(default = \"...\")] fields in old durable payloads should call the configured default function: {generated}"
    );
    assert!(
        generated.contains("default_reset_token ()"),
        "explicit serde defaults should beat the generic Option::None fallback: {generated}"
    );
}

#[test]
fn pascal_case_simple() {
    assert_eq!(pascal_case("title"), "Title");
}

#[test]
fn pascal_case_multi_word() {
    assert_eq!(pascal_case("approved_at"), "ApprovedAt");
}

#[test]
fn pascal_case_single_char() {
    assert_eq!(pascal_case("x"), "X");
}

// ── RED: etag() derivation from #[lock_version] ────────────────────────

#[test]
fn lock_version_model_emits_etag_method() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
                #[lock_version]
                pub lock_version: i64,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("pub fn etag"),
        "model with #[lock_version] must emit `pub fn etag`: {generated}"
    );
}

#[test]
fn model_without_lock_version_does_not_emit_etag_method() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        !generated.contains("pub fn etag"),
        "model without #[lock_version] must NOT emit `pub fn etag`: {generated}"
    );
}

#[test]
fn etag_method_calls_into_etag_on_lock_version_field() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
                #[lock_version]
                pub lock_version: i64,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("IntoETag") || generated.contains("into_etag"),
        "etag() must call IntoETag::into_etag on the lock_version field: {generated}"
    );
    assert!(
        generated.contains("lock_version"),
        "etag() method body must reference the lock_version field: {generated}"
    );
}

// ── RED: declarative state machines ───────────────────────────────────────
// These tests define the expected generated API for `#[state_machine(...)]`
// field attributes. All will fail until the feature is implemented.

#[test]
fn state_machine_emits_can_transition_method() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                    processing -> shipped,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("can_transition_status_to"),
        "#[state_machine] must emit `can_transition_status_to`: {generated}"
    );
}

#[test]
fn state_machine_emits_transition_to_method() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("transition_status_to"),
        "#[state_machine] must emit `transition_status_to`: {generated}"
    );
}

#[test]
fn state_machine_emits_transitions_constant() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                    processing -> shipped,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("__AUTUMN_SM_STATUS_TRANSITIONS"),
        "#[state_machine] must emit `__AUTUMN_SM_STATUS_TRANSITIONS` constant: {generated}"
    );
}

#[test]
fn state_machine_transition_table_contains_from_to_pairs() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                    processing -> shipped,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("\"pending\"") && generated.contains("\"processing\""),
        "transition table must contain the from/to state strings: {generated}"
    );
    assert!(
        generated.contains("\"shipped\""),
        "transition table must contain all destination states: {generated}"
    );
}

#[test]
fn list_helpers_allowlist_is_typed_and_injection_safe() {
    // #1126 AC5: the generated sort/filter DSL is an allowlist of the
    // model's OWN columns, matched with typed Diesel expressions. An
    // attacker-supplied `sort=id;DROP TABLE users` has no match arm, so it
    // can only ever hit the default `_ =>` arm (order by the primary key).
    // Assert this STRUCTURALLY — there is no code path that interpolates a
    // request-supplied column name into SQL.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
                pub views: i64,
                pub published: bool,
            }
        },
    );
    let generated = output.to_string();

    // The order helper matches on `query.sort()` with a typed column arm
    // per real column, plus a primary-key default.
    assert!(
        generated.contains("fn __autumn_list_apply_order"),
        "model must generate the ordering helper: {generated}"
    );
    assert!(
        generated.contains("Some (\"title\")")
            && generated.contains("Some (\"views\")")
            && generated.contains("Some (\"published\")"),
        "each real column must be an allowlisted sort arm: {generated}"
    );
    // The default arm orders by the primary key — this is where every
    // unknown/malicious `sort` lands.
    assert!(
        generated.contains("__q . order (posts :: id . desc ())"),
        "unknown sort must fall back to the primary-key default order: {generated}"
    );

    // The filter helper matches on the column key with typed `.eq(..)` on
    // real columns only (non-null String/integer/bool).
    assert!(
        generated.contains("fn __autumn_list_apply_filters"),
        "model must generate the filter helper: {generated}"
    );
    assert!(
        generated.contains("posts :: title . eq")
            && generated.contains("posts :: views . eq")
            && generated.contains("posts :: published . eq"),
        "filters must be typed column equality on allowlisted columns: {generated}"
    );

    // Injection safety, asserted structurally: NO request-derived string is
    // ever turned into SQL. There is no raw `sql_query`, no `ORDER BY`
    // string, and no `format!` building a clause. The only way a column
    // reaches SQL is through the compile-time-checked `posts :: <col>` paths
    // above, so `id;DROP TABLE users` (which is not a column) is inert.
    let order_start = generated
        .find("fn __autumn_list_apply_order")
        .expect("order helper present");
    let filter_start = generated
        .find("fn __autumn_list_apply_filters")
        .expect("filter helper present");
    let helpers_region = {
        let lo = order_start.min(filter_start);
        // Grab a generous window covering both helper bodies.
        &generated[lo..(lo + 4000).min(generated.len())]
    };
    assert!(
        !helpers_region.contains("sql_query") && !helpers_region.contains("ORDER BY"),
        "sort/filter must never build raw SQL from request input: {helpers_region}"
    );
    assert!(
        !helpers_region.contains("format !"),
        "sort/filter must never string-format a column into a query: {helpers_region}"
    );
}

#[test]
fn state_machine_with_guard_calls_guard_method() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    processing -> shipped: "can_ship",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("can_ship"),
        "guarded transition must call the guard method `can_ship`: {generated}"
    );
}

#[test]
fn state_machine_guard_stored_in_transition_table() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    processing -> shipped: "can_ship",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("Some (\"can_ship\")") || generated.contains("Some(\"can_ship\")"),
        "guarded transition must store the guard name in the transition table: {generated}"
    );
}

#[test]
fn state_machine_unguarded_transition_table_entry_has_none() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("None"),
        "unguarded transition must store None in the transition table: {generated}"
    );
}

#[test]
fn state_machine_transition_method_returns_autumn_result() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("AutumnResult"),
        "transition_*_to must return AutumnResult: {generated}"
    );
}

#[test]
fn state_machine_attribute_not_leaked_to_diesel_struct() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    // The `state_machine` attribute must not appear inside the Diesel struct
    // definition — Diesel doesn't know about it and would emit errors.
    // We check that it does NOT appear as a field-level #[state_machine].
    // The generated constant/methods may contain the word though.
    let struct_block = generated
        .find("pub struct Order")
        .map_or("", |i| &generated[i..i + 500]);
    assert!(
        !struct_block.contains("# [state_machine]") && !struct_block.contains("#[state_machine]"),
        "`state_machine` attribute must not appear on the generated Diesel struct field: {struct_block}"
    );
}

#[test]
fn state_machine_on_non_string_field_is_rejected() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(pending -> processing))]
                pub amount: i64,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("only supported on `String` fields"),
        "#[state_machine] on a non-String field must emit a compile error: {generated}"
    );
}

#[test]
fn state_machine_duplicate_attribute_on_same_field_is_rejected() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(pending -> processing))]
                #[state_machine(transitions(processing -> shipped))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("multiple `#[state_machine]` attributes are not allowed"),
        "duplicate #[state_machine] on same field must emit a compile error: {generated}"
    );
}

#[test]
fn state_machine_invalid_guard_identifier_is_rejected() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing: "can-ship",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("not a valid Rust identifier"),
        "invalid guard identifier must emit a compile error: {generated}"
    );
}

#[test]
fn state_machine_raw_identifier_field_generates_clean_names() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                ))]
                pub r#type: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("can_transition_type_to"),
        "raw identifier field must strip r# prefix for generated method name: {generated}"
    );
    assert!(
        generated.contains("__AUTUMN_SM_TYPE_TRANSITIONS"),
        "raw identifier field must strip r# prefix for generated const name: {generated}"
    );
}

// ── on_commit transition effects (#1973) ──────────────────────────────────

#[test]
fn state_machine_without_on_commit_does_not_emit_on_conn_method() {
    // A machine with no `on_commit` edge is byte-for-byte unchanged: no
    // `_on_conn` method and no `TransitionEffect`/`enqueue_on_conn` code.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                    processing -> shipped: "can_ship",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        !generated.contains("transition_status_to_on_conn"),
        "no `on_commit` edge must not emit the `_on_conn` method: {generated}"
    );
    assert!(
        !generated.contains("TransitionEffect") && !generated.contains("enqueue_on_conn"),
        "no `on_commit` edge must not emit any effect codegen: {generated}"
    );
}

#[test]
fn state_machine_on_commit_emits_on_conn_method() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                    processing -> shipped: on_commit = SendShippedEmailJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("transition_status_to_on_conn"),
        "an `on_commit` edge must emit the connection-taking method: {generated}"
    );
    assert!(
        generated.contains("AsyncPgConnection"),
        "the `_on_conn` method must take a connection: {generated}"
    );
    // The job is enqueued transactionally by its registered NAME.
    assert!(
        generated.contains("enqueue_on_conn")
            && generated.contains("< SendShippedEmailJob > :: NAME"),
        "the effect must enqueue the named job on the connection: {generated}"
    );
}

#[test]
fn state_machine_on_conn_method_needs_the_postgres_feature() {
    // The method takes `AsyncPgConnection`. A SQLite-only app has no such
    // type, so the method compiles only with `postgres` (#2605).
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> shipped: on_commit = SendShippedEmailJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    let gate = generated
        .find(":: autumn_web :: __if_postgres !")
        .expect("the `_on_conn` impl must sit in `__if_postgres!`");
    let method = generated
        .find("transition_status_to_on_conn")
        .expect("the `_on_conn` method must be emitted");
    assert!(gate < method, "{generated}");
}

#[test]
fn id_only_model_upsert_uses_the_backend_neutral_excluded() {
    // `diesel::pg` does not exist in a SQLite-only build (#2605).
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Tag {
                #[id]
                pub id: i64,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        !generated.contains("pg :: upsert :: excluded"),
        "an id-only model must not name `diesel::pg`: {generated}"
    );
    assert!(
        generated.contains("diesel :: upsert :: excluded"),
        "{generated}"
    );
}

#[test]
fn state_machine_on_commit_enqueues_the_borrowed_effect_payload() {
    // The enqueued args are only serialized, so the effect is built as the
    // borrowed `TransitionEffectRef` twin (same JSON as `TransitionEffect`):
    // the macro-time names go in as literals and the per-call record id and
    // idempotency key are borrowed, instead of four `String::from` copies.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                    processing -> shipped: on_commit = SendShippedEmailJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains(":: autumn_web :: __private :: TransitionEffectRef {"),
        "the effect payload must be the borrowed twin: {generated}"
    );
    for field in [
        "model : \"Order\" ,",
        "field : \"status\" ,",
        "record_id : & __record_id ,",
        "from_state : \"processing\" ,",
        "to_state : \"shipped\" ,",
        "idempotency_key : & __idempotency_key ,",
    ] {
        assert!(
            generated.contains(field),
            "the effect payload must carry `{field}`: {generated}"
        );
    }
    assert!(
        !generated.contains("from_state : :: std :: string :: String :: from"),
        "the literal state names must not be copied into owned Strings: {generated}"
    );
    assert!(
        !generated.contains(":: autumn_web :: TransitionEffect {"),
        "the owned payload must no longer be built: {generated}"
    );
}

#[test]
fn state_machine_on_commit_enqueues_only_on_the_named_edge() {
    // Only `processing -> shipped` carries an effect; `pending -> processing`
    // must not enqueue anything. The effect arm keys on both from/to states.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                    processing -> shipped: on_commit = SendShippedEmailJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    // Exactly one enqueue call is generated (the single effect edge).
    assert_eq!(
        generated.matches("enqueue_on_conn").count(),
        1,
        "exactly the one `on_commit` edge must enqueue: {generated}"
    );
    // The effect arm dispatches on the fired edge's from/to pair.
    assert!(
        generated.contains("(\"processing\" , \"shipped\")"),
        "the effect arm must match the fired edge: {generated}"
    );
}

#[test]
fn state_machine_on_commit_derives_idempotency_key_from_edge_context() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    processing -> shipped: on_commit = SendShippedEmailJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    // The idempotency key is model:field:record_id:from:to and is carried on
    // the TransitionEffect payload so a `unique, by = ["idempotency_key"]`
    // job coalesces a retried transition.
    assert!(
        generated.contains("idempotency_key"),
        "the effect must carry a derived idempotency key: {generated}"
    );
    assert!(
        generated.contains("\"{}:{}:{}:{}:{}\""),
        "the idempotency key must combine model/field/record_id/from/to: {generated}"
    );
    assert!(
        generated.contains("\"Order\"") && generated.contains("\"status\""),
        "the key must embed the model and field names: {generated}"
    );
    // The record id is derived from the primary-key field.
    assert!(
        generated.contains("self . id"),
        "the record id must come from the primary key: {generated}"
    );
}

#[test]
fn state_machine_guard_and_on_commit_compose_on_one_edge() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Article {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    draft -> published,
                    published -> archived: guard = "can_archive", on_commit = AnnounceArchiveJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    // The guard is still stored in the const table and dispatched in can_*.
    assert!(
        generated.contains("Some (\"can_archive\")"),
        "guard must remain in the transition table when composed with on_commit: {generated}"
    );
    assert!(
        generated.contains("self . can_archive ()"),
        "guarded+effect edge must still call the guard in `can_transition_*`: {generated}"
    );
    // The effect is emitted for the same edge.
    assert!(
        generated.contains("transition_status_to_on_conn")
            && generated.contains("< AnnounceArchiveJob > :: NAME"),
        "the composed edge must also enqueue its on_commit job: {generated}"
    );
}

#[test]
fn state_machine_on_commit_unknown_meta_key_is_rejected() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    processing -> shipped: bogus = "x",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("compile_error") && generated.contains("on_commit = <Job>"),
        "an unknown per-edge meta key must emit a compile error: {generated}"
    );
    // The refreshed unknown-key message now also advertises `on = "..."`.
    assert!(
        generated.contains("`on = "),
        "the unknown per-edge meta key error must mention `on = \"...\"`: {generated}"
    );
}

// ── sync `on = "handler"` transition effects (#1973) ──────────────────────

#[test]
fn state_machine_on_sync_effect_emits_on_conn_method() {
    // An edge with a sync `on = "handler"` emits the connection-taking
    // method whose fired-edge arm calls `self.<handler>(conn).await?`.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    pending -> processing,
                    processing -> shipped: on = "record_audit",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("transition_status_to_on_conn"),
        "an `on` edge must emit the connection-taking method: {generated}"
    );
    assert!(
        generated.contains("AsyncPgConnection"),
        "the `_on_conn` method must take a connection: {generated}"
    );
    // The sync effect calls the named `&self` handler with the connection.
    assert!(
        generated.contains("self . record_audit (conn) . await ?"),
        "the `on` edge must call its handler in-transaction: {generated}"
    );
}

#[test]
fn state_machine_on_sync_effect_only_does_not_enqueue() {
    // An `on`-only machine (no `on_commit` anywhere) emits the method but no
    // after-commit enqueue/`TransitionEffect` codegen.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    processing -> shipped: on = "record_audit",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("transition_status_to_on_conn"),
        "an `on` edge must still emit the connection-taking method: {generated}"
    );
    assert!(
        !generated.contains("enqueue_on_conn") && !generated.contains("TransitionEffect"),
        "an `on`-only machine must not emit after-commit effect codegen: {generated}"
    );
}

#[test]
fn state_machine_on_and_on_commit_compose_on_one_edge() {
    // A single edge with both `on` and `on_commit` emits both effects, with
    // the sync handler call ordered BEFORE the after-commit enqueue.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    processing -> shipped: on = "record_audit", on_commit = SendShippedEmailJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    let sync_at = generated
        .find("self . record_audit (conn) . await ?")
        .expect("sync handler call must be emitted");
    let commit_at = generated
        .find("enqueue_on_conn")
        .expect("on_commit enqueue must be emitted");
    assert!(
        sync_at < commit_at,
        "the sync `on` handler must run before the `on_commit` enqueue: {generated}"
    );
    assert!(
        generated.contains("< SendShippedEmailJob > :: NAME"),
        "the composed edge must enqueue its on_commit job: {generated}"
    );
}

#[test]
fn state_machine_guard_and_on_and_on_commit_compose() {
    // Guard + sync `on` + `on_commit` on one edge: the guard stays in the
    // const table and `can_*` dispatch; both effects emit.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Article {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    draft -> published,
                    published -> archived: guard = "can_archive", on = "audit", on_commit = AnnounceArchiveJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    // Guard remains in the transition table and `can_*` dispatch.
    assert!(
        generated.contains("Some (\"can_archive\")"),
        "guard must remain in the transition table when composed: {generated}"
    );
    assert!(
        generated.contains("self . can_archive ()"),
        "guarded edge must still call the guard in `can_transition_*`: {generated}"
    );
    // Both effects emit on the composed edge.
    assert!(
        generated.contains("self . audit (conn) . await ?"),
        "the composed edge must run its sync `on` handler: {generated}"
    );
    assert!(
        generated.contains("< AnnounceArchiveJob > :: NAME"),
        "the composed edge must enqueue its on_commit job: {generated}"
    );
}

#[test]
fn state_machine_duplicate_on_is_rejected() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(transitions(
                    processing -> shipped: on = "a", on = "b",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("compile_error") && generated.contains("duplicate `on`"),
        "a duplicate `on` on one edge must emit a compile error: {generated}"
    );
}

// ── #[state_machine(lifecycle = Enum)] derivation (#1911) ─────────────────

#[test]
fn state_machine_lifecycle_const_aliases_trait_table() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState)]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    // The transitions const is an alias of the enum's Lifecycle trait const,
    // so the table is defined once on the enum and stays typed.
    assert!(
        generated.contains("__AUTUMN_SM_STATUS_TRANSITIONS"),
        "lifecycle SM must emit the transitions const: {generated}"
    );
    assert!(
        generated
            .contains("< OrderState as :: autumn_web :: Lifecycle > :: STATE_MACHINE_TRANSITIONS"),
        "lifecycle SM const must alias the enum's Lifecycle trait table: {generated}"
    );
    // No inline string edges are baked into the model — the source of truth
    // is the enum.
    assert!(
        !generated.contains("(\"pending\""),
        "lifecycle SM must not inline literal edge strings: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_emits_predicate_and_transition_methods() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState)]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("can_transition_status_to"),
        "lifecycle SM must emit `can_transition_status_to`: {generated}"
    );
    assert!(
        generated.contains("transition_status_to"),
        "lifecycle SM must emit `transition_status_to`: {generated}"
    );
    assert!(
        generated.contains("AutumnResult"),
        "lifecycle SM `transition_*_to` must return AutumnResult: {generated}"
    );
    // The predicate iterates the derived table (no literal match arms are
    // possible — the edge strings live on the enum).
    assert!(
        generated.contains(". iter ()") && generated.contains(". any"),
        "lifecycle SM predicate must iterate the derived table: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_accepts_path_reference() {
    // A module-qualified path to the lifecycle enum is accepted.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = crate::states::OrderState)]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
            generated.contains(
                "< crate :: states :: OrderState as :: autumn_web :: Lifecycle > :: STATE_MACHINE_TRANSITIONS"
            ),
            "lifecycle SM must accept a qualified path to the enum: {generated}"
        );
}

#[test]
fn state_machine_lifecycle_on_non_string_field_is_rejected() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState)]
                pub amount: i64,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("only supported on `String` fields"),
        "lifecycle SM on a non-String field must be rejected: {generated}"
    );
}

// ── lifecycle `effects(...)` per-edge effects (#1973) ─────────────────────

#[test]
fn state_machine_lifecycle_with_effects_emits_on_conn_method() {
    // An `effects(...)` clause routes the lifecycle path through the shared
    // `_on_conn` emitter: the connection-taking method is emitted, keyed on
    // the fired edge, and enqueues the named job.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState, effects(
                    processing -> shipped: on_commit = SendShippedEmailJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("transition_status_to_on_conn"),
        "a lifecycle `effects` edge must emit the connection-taking method: {generated}"
    );
    // The const still aliases the enum's trait table (transitions come from
    // the enum, effects come from the binding site).
    assert!(
        generated
            .contains("< OrderState as :: autumn_web :: Lifecycle > :: STATE_MACHINE_TRANSITIONS"),
        "lifecycle `effects` must not replace the enum-derived transition table: {generated}"
    );
    assert!(
        generated.contains("enqueue_on_conn")
            && generated.contains("< SendShippedEmailJob > :: NAME"),
        "the effect must enqueue the named job on the connection: {generated}"
    );
    assert!(
        generated.contains("(\"processing\" , \"shipped\")"),
        "the effect arm must match the fired edge: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_without_effects_emits_no_on_conn_method() {
    // A plain `lifecycle = <Enum>` (no `effects(...)`) is byte-for-byte
    // unchanged: no `_on_conn` method and no after-commit effect codegen.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState)]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        !generated.contains("transition_status_to_on_conn"),
        "a lifecycle SM with no `effects` must not emit the `_on_conn` method: {generated}"
    );
    assert!(
        !generated.contains("enqueue_on_conn"),
        "a lifecycle SM with no `effects` must not emit after-commit effect codegen: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_effects_sync_on_emits_handler_call() {
    // An `on = "handler"` effect edge emits the in-transaction handler call
    // and, being `on`-only, no after-commit enqueue.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState, effects(
                    shipped -> archived: on = "audit",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("transition_status_to_on_conn"),
        "a lifecycle `on` effect edge must emit the connection-taking method: {generated}"
    );
    assert!(
        generated.contains("self . audit (conn) . await ?"),
        "the `on` effect must call its handler in-transaction: {generated}"
    );
    assert!(
        !generated.contains("enqueue_on_conn"),
        "an `on`-only lifecycle effect must not emit after-commit codegen: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_effects_guard_is_rejected() {
    // Guards are meaningless on lifecycle edges (the runtime table validator
    // ignores them), so declaring one on an `effects(...)` edge is an error.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState, effects(
                    processing -> shipped: guard = "can_ship",
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("compile_error"),
        "a guard on a lifecycle `effects` edge must be rejected: {generated}"
    );
    assert!(
        generated.contains("guards are not supported"),
        "the rejection must mention guards not being supported: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_effects_empty_edge_is_rejected() {
    // An `effects(...)` edge with neither `on` nor `on_commit` is pointless
    // and rejected — declare it in the enum's transition table instead.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState, effects(
                    processing -> shipped,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("compile_error"),
        "an effect-less `effects` edge must be rejected: {generated}"
    );
    assert!(
        generated.contains("must declare `on"),
        "the rejection must require an `on`/`on_commit` effect: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_effects_derive_idempotency_key() {
    // The lifecycle path reuses the identical idempotency-key derivation as
    // the inline path: model:field:record_id:from:to.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState, effects(
                    processing -> shipped: on_commit = SendShippedEmailJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("idempotency_key"),
        "the effect must carry a derived idempotency key: {generated}"
    );
    assert!(
        generated.contains("\"{}:{}:{}:{}:{}\""),
        "the idempotency key must combine model/field/record_id/from/to: {generated}"
    );
    assert!(
        generated.contains("\"Order\"") && generated.contains("\"status\""),
        "the key must embed the model and field names: {generated}"
    );
    assert!(
        generated.contains("self . id"),
        "the record id must come from the primary key: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_effects_emit_edge_validation_asserts() {
    // Issue #1973: on the lifecycle path an `effects(...)` edge that is not a
    // real transition of the referenced enum would otherwise compile with a
    // silently-unreachable match arm and drop the effect. The codegen emits a
    // per-edge compile-time const assertion against the enum's
    // `STATE_MACHINE_TRANSITIONS` table to reject that at compile time.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState, effects(
                    processing -> shipped: on_commit = SendShippedEmailJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("__transition_edge_declared"),
        "each effect edge must be validated against the lifecycle table: {generated}"
    );
    assert!(
        generated.contains("const _ : () ="),
        "the edge validation must be a compile-time const assertion: {generated}"
    );
    assert!(
        generated.contains("STATE_MACHINE_TRANSITIONS"),
        "the assertion must check the referenced enum's transition table: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_without_effects_emits_no_edge_validation() {
    // A plain `lifecycle = <Enum>` (no `effects(...)`) must be byte-identical
    // to before: no per-edge validation assertions are emitted.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState)]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        !generated.contains("__transition_edge_declared"),
        "a no-effects lifecycle model must emit no edge validation: {generated}"
    );
}

#[test]
fn state_machine_lifecycle_effects_normalize_raw_identifier_edges() {
    // Codex P2 on #2027: a lifecycle effect edge naming a raw-identifier
    // variant (e.g. `ready -> r#type`) must be normalized to the enum's
    // already-stripped `STATE_MACHINE_TRANSITIONS` entry (`"type"`) — the
    // `#[lifecycle]` macro strips `r#` when building that table, but the
    // effect edge parsed here preserves it. Both the compile-time edge
    // assertion and the runtime effect match arm must use the stripped name
    // so a real edge is not falsely rejected and the effect is not silently
    // dropped.
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(lifecycle = OrderState, effects(
                    ready -> r#type: on_commit = SendTypedJob,
                ))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    // The stripped name is what the enum table stores and what the codegen
    // (const assertion, match arm, idempotency key) must emit.
    assert!(
        generated.contains("\"type\""),
        "normalized effect edge must use the stripped `type` state: {generated}"
    );
    // The raw-identifier form must never survive into an assertion / match
    // literal — that is exactly the mismatch the bug produced.
    assert!(
        !generated.contains("\"r#type\""),
        "the raw `r#type` form must be stripped before codegen: {generated}"
    );
    // The per-edge validation is still emitted (now against the aligned name).
    assert!(
        generated.contains("__transition_edge_declared"),
        "the normalized edge must still be validated at compile time: {generated}"
    );
}

#[test]
fn state_machine_unknown_argument_is_rejected() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Order {
                #[id]
                pub id: i64,
                #[state_machine(bogus(pending -> processing))]
                pub status: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("expected `transitions(...)` or `lifecycle = <Enum>`"),
        "an unknown #[state_machine] argument must be rejected: {generated}"
    );
}

#[test]
fn state_machine_multiple_fields_emit_separate_methods() {
    let output = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Ticket {
                #[id]
                pub id: i64,
                #[state_machine(transitions(open -> in_progress, in_progress -> closed))]
                pub status: String,
                #[state_machine(transitions(low -> medium, medium -> high))]
                pub priority: String,
            }
        },
    );
    let generated = output.to_string();
    assert!(
        generated.contains("can_transition_status_to"),
        "multi-sm model must emit `can_transition_status_to`: {generated}"
    );
    assert!(
        generated.contains("can_transition_priority_to"),
        "multi-sm model must emit `can_transition_priority_to`: {generated}"
    );
    assert!(
        generated.contains("transition_status_to"),
        "multi-sm model must emit `transition_status_to`: {generated}"
    );
    assert!(
        generated.contains("transition_priority_to"),
        "multi-sm model must emit `transition_priority_to`: {generated}"
    );
}

// ── Datetime control/deserializer selection per type (#1135) ─────────

/// Every `jiff` type the picker serves has a matching tolerant
/// deserializer. Any other date-time type has none, so it falls back to a
/// text control; giving it the picker would 400 every submission.
#[test]
fn form_control_tokens_gives_the_picker_to_jiff_date_times_only() {
    let control = |ty: syn::Type| form_control_tokens(&ty, false).to_string();

    for ty in [
        syn::parse_quote!(autumn_web::time::Timestamp),
        syn::parse_quote!(Timestamp),
        syn::parse_quote!(jiff::civil::DateTime),
        syn::parse_quote!(civil::DateTime),
        syn::parse_quote!(jiff::ZonedDateTime),
    ] {
        let got = control(ty);
        assert!(got.contains("FieldControl :: DateTime"), "{got}");
    }
    let date = control(syn::parse_quote!(civil::Date));
    assert!(date.contains("FieldControl :: Date"), "{date}");

    for ty in [
        syn::parse_quote!(chrono::DateTime<chrono::Utc>),
        syn::parse_quote!(chrono::DateTime<chrono::FixedOffset>),
        syn::parse_quote!(sea_orm::prelude::DateTime),
    ] {
        let got = control(ty);
        assert!(got.contains("FieldControl :: Text"), "{got}");
    }
}

/// Issue #3405: a time-of-day column renders the native time input.
#[test]
fn form_control_tokens_maps_a_time_of_day_to_a_time_input() {
    for ty in [
        syn::parse_quote!(autumn_web::time::civil::Time),
        syn::parse_quote!(civil::Time),
    ] {
        let control = form_control_tokens(&ty, false).to_string();
        assert!(control.contains("FieldControl :: Time"), "{control}");
    }
}

/// The deserializer wiring must stay in lockstep with the control choice
/// above: each picker type gets its tolerant deserializer (`_option` for
/// nullable), everything else keeps its own `Deserialize`.
#[test]
fn datetime_local_serde_attr_matches_the_field_type() {
    let attr = |ty: syn::Type| datetime_local_serde_attr(&ty).map(|t| t.to_string());

    let utc = attr(syn::parse_quote!(autumn_web::time::Timestamp)).unwrap();
    assert!(utc.contains("deserialize_datetime_local_utc"), "{utc}");

    let local = attr(syn::parse_quote!(jiff::ZonedDateTime)).unwrap();
    assert!(
        local.contains("deserialize_datetime_local_local"),
        "{local}"
    );
    assert!(!local.contains("_option"), "{local}");

    let nullable = attr(syn::parse_quote!(Option<jiff::ZonedDateTime>)).unwrap();
    assert!(
        nullable.contains("deserialize_datetime_local_local_option"),
        "{nullable}"
    );
    assert!(nullable.contains("default"), "{nullable}");

    let civil = attr(syn::parse_quote!(civil::DateTime)).unwrap();
    assert!(
        civil.contains("deserialize_naive_datetime_local"),
        "{civil}"
    );

    assert_eq!(attr(syn::parse_quote!(civil::Date)), None);
    assert_eq!(attr(syn::parse_quote!(chrono::DateTime<chrono::Utc>)), None);
    assert_eq!(attr(syn::parse_quote!(chrono::NaiveDateTime)), None);
}

// ── Time columns bind through the `autumn_web::db` wrappers ───────────

#[test]
fn jiff_time_type_reads_the_name_and_its_qualifier() {
    let kind = |ty: syn::Type| jiff_time_type(&ty);
    let column = |c| Some(JiffTime::Column(c));
    assert_eq!(
        kind(syn::parse_quote!(Timestamp)),
        column(TimeColumn::Timestamp)
    );
    assert_eq!(
        kind(syn::parse_quote!(jiff::Timestamp)),
        column(TimeColumn::Timestamp)
    );
    assert_eq!(
        kind(syn::parse_quote!(autumn_web::time::Timestamp)),
        column(TimeColumn::Timestamp)
    );
    assert_eq!(
        kind(syn::parse_quote!(DateTime)),
        column(TimeColumn::DateTime)
    );
    assert_eq!(
        kind(syn::parse_quote!(autumn_web::time::civil::DateTime)),
        column(TimeColumn::DateTime)
    );
    assert_eq!(
        kind(syn::parse_quote!(civil::Date)),
        column(TimeColumn::Date)
    );
    assert_eq!(kind(syn::parse_quote!(Time)), column(TimeColumn::Time));
    assert_eq!(
        kind(syn::parse_quote!(jiff::ZonedDateTime)),
        Some(JiffTime::Zoned)
    );

    // Another crate's type of the same name, a qualified application
    // type, and `chrono`'s generic `DateTime` are left alone.
    for ty in [
        syn::parse_quote!(prost_types::Timestamp),
        syn::parse_quote!(time::Date),
        syn::parse_quote!(crate::Date),
        syn::parse_quote!(sea_orm::prelude::DateTime),
        syn::parse_quote!(chrono::DateTime<chrono::Utc>),
        syn::parse_quote!(chrono::NaiveDateTime),
    ] {
        assert_eq!(kind(ty), None);
    }
}

#[test]
fn time_column_diesel_attr_names_the_wrapper_for_the_column_type() {
    let attr =
        |ty: syn::Type, read: bool| time_column_diesel_attr(&ty, read).map(|t| t.to_string());
    let ts = attr(syn::parse_quote!(autumn_web::time::Timestamp), true).unwrap();
    assert!(
        ts.contains("serialize_as = :: autumn_web :: db :: SqlTimestamp"),
        "{ts}"
    );
    assert!(
        ts.contains("deserialize_as = :: autumn_web :: db :: SqlTimestamp"),
        "{ts}"
    );

    let nullable = attr(syn::parse_quote!(Option<civil::DateTime>), false).unwrap();
    assert!(
        nullable.contains("serialize_as = :: autumn_web :: db :: SqlNullableDateTime"),
        "{nullable}"
    );
    assert!(!nullable.contains("deserialize_as"), "{nullable}");

    let date = attr(syn::parse_quote!(civil::Date), false).unwrap();
    assert!(date.contains("SqlDate"), "{date}");
    let time = attr(syn::parse_quote!(Option<civil::Time>), true).unwrap();
    assert!(time.contains("SqlNullableTime"), "{time}");

    // A zoned value and every non-time type have no column wrapper.
    assert_eq!(attr(syn::parse_quote!(jiff::ZonedDateTime), true), None);
    assert_eq!(attr(syn::parse_quote!(String), true), None);
    assert_eq!(attr(syn::parse_quote!(chrono::NaiveDateTime), true), None);
}

#[test]
fn legacy_chrono_time_hint_names_the_jiff_replacement() {
    let hint = |ty: syn::Type| legacy_chrono_time_hint(&ty);
    let naive = hint(syn::parse_quote!(chrono::NaiveDateTime)).unwrap();
    assert!(
        naive.contains("autumn_web::time::civil::DateTime"),
        "{naive}"
    );
    let date = hint(syn::parse_quote!(Option<NaiveDate>)).unwrap();
    assert!(date.contains("autumn_web::time::civil::Date"), "{date}");
    let time = hint(syn::parse_quote!(NaiveTime)).unwrap();
    assert!(time.contains("autumn_web::time::civil::Time"), "{time}");
    let zoned = hint(syn::parse_quote!(DateTime<Utc>)).unwrap();
    assert!(zoned.contains("autumn_web::time::Timestamp"), "{zoned}");

    assert_eq!(hint(syn::parse_quote!(civil::DateTime)), None);
    assert_eq!(hint(syn::parse_quote!(Timestamp)), None);
    assert_eq!(hint(syn::parse_quote!(String)), None);
}

#[test]
fn a_model_with_a_chrono_time_field_fails_with_the_jiff_hint() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Event {
                #[id]
                pub id: i64,
                pub starts_at: chrono::NaiveDateTime,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("compile_error")
            && generated.contains("autumn_web::time::civil::DateTime"),
        "a chrono field must fail naming the jiff type: {generated}"
    );
}

#[test]
fn a_model_with_a_time_column_wraps_it_on_every_generated_struct() {
    let input: syn::ItemStruct = syn::parse_quote! {
        pub struct Event {
            #[id]
            pub id: i64,
            pub starts_at: autumn_web::time::Timestamp,
            pub ends_at: Option<autumn_web::time::Timestamp>,
        }
    };
    let generated = model_macro(quote! {}, quote! { #input }).to_string();
    assert!(
            generated.contains(
                "serialize_as = :: autumn_web :: db :: SqlTimestamp , deserialize_as = :: autumn_web :: db :: SqlTimestamp"
            ),
            "the read struct loads through the wrapper: {generated}"
        );
    assert!(
        generated.contains("serialize_as = :: autumn_web :: db :: SqlNullableTimestamp"),
        "a nullable column uses the nullable wrapper: {generated}"
    );
    assert!(
        generated.contains("ExpressionMethods as _"),
        "the derives' `column.eq(..)` needs the trait in scope: {generated}"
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
fn model_macro_pipeline_has_no_leaked_autumn_web_after_override() {
    use autumn_macros_support::crate_path::{finalize, set_target};

    let _guard = set_target(Some("renamed_autumn_web"));
    let item = quote! {
        struct Post {
            #[id]
            id: i64,
            title: String,
        }
    };
    let generated = model_macro(quote! {}, item);
    let rewritten = finalize(generated);
    let s = ts_string(&rewritten);
    assert_no_leaked_autumn_web_token_path(&s);
    assert!(s.contains("renamed_autumn_web"), "got: {s}");
    // The `deserialize_with`/`#[serde(crate = "...")]` string values this
    // pipeline builds (issue #1828's original literal-rewrite targets)
    // must reflect the active target too — proving `current_target()` at
    // the source beats the removed post-hoc literal rewrite.
    assert!(
        s.contains("renamed_autumn_web :: reexports :: serde"),
        "got: {s}"
    );
}

// ── `UpdateX` round trip: `Unchanged` is absent on the wire ──────────

/// The body of `struct <name> { … }` in `generated`.
fn struct_body<'a>(generated: &'a str, name: &str) -> &'a str {
    let tail = generated
        .split(&format!("struct {name} {{"))
        .nth(1)
        .unwrap_or_else(|| panic!("{name} must be emitted: {generated}"));
    &tail[..tail.find('}').unwrap_or(tail.len())]
}

#[test]
fn update_patch_fields_skip_unchanged_on_serialize() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub title: String,
                pub body: Option<String>,
            }
        },
    )
    .to_string();
    let body = struct_body(&generated, "UpdatePost");
    let attr = "# [serde (default , skip_serializing_if = \
                \"::autumn_web::hooks::Patch::is_unchanged\")]";
    assert_eq!(
        body.matches(attr).count(),
        2,
        "every Patch field must skip `Unchanged` and default when absent: {body}"
    );
}

#[test]
fn update_lock_version_field_is_not_skipped() {
    let generated = model_macro(
        quote! {},
        quote! {
            pub struct Doc {
                #[id]
                pub id: i64,
                pub title: String,
                #[lock_version]
                pub version: i32,
            }
        },
    )
    .to_string();
    let body = struct_body(&generated, "UpdateDoc");
    assert_eq!(
        body.matches("skip_serializing_if").count(),
        1,
        "only the Patch field may skip, never the lock version: {body}"
    );
}

#[test]
fn classified_update_field_keeps_skip_serializing_only() {
    let generated = classified_model();
    let body = struct_body(&generated, "UpdateCustomer");
    let email = body
        .split("pub email")
        .next()
        .and_then(|before| before.rsplit("pub name").next())
        .expect("email field attributes");
    assert!(
        email.contains("skip_serializing") && !email.contains("skip_serializing_if"),
        "a classified field never serializes, so it needs no skip test: {email}"
    );
    assert!(
        email.contains("# [serde (default)]"),
        "an absent classified field must still decode as Unchanged: {email}"
    );
}

#[test]
fn update_skip_path_follows_a_renamed_crate() {
    use autumn_macros_support::crate_path::set_target;

    let _guard = set_target(Some("renamed_autumn_web"));
    let generated = model_macro(
        quote! {},
        quote! {
            struct Post {
                #[id]
                id: i64,
                title: String,
            }
        },
    )
    .to_string();
    assert!(
        generated.contains("\"::renamed_autumn_web::hooks::Patch::is_unchanged\""),
        "the skip path is a string, so it must name the renamed crate: {generated}"
    );
}

// ── Typed column consts ─────────────────────────────────────────────────

/// Expand a model and return the generated tokens as one string.
fn column_const_expansion(attr: TokenStream, item: TokenStream) -> String {
    model_macro(attr, item).to_string()
}

#[test]
fn model_emits_one_column_const_per_field() {
    let generated = column_const_expansion(
        TokenStream::new(),
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub votes: i64,
                pub published_at: autumn_web::time::Timestamp,
            }
        },
    );
    for field in ["id", "votes", "published_at"] {
        let expected = format!("pub const {field} : posts :: {field} = posts :: {field} ;");
        assert!(
            generated.contains(&expected),
            "missing column const `{expected}` in: {generated}"
        );
    }
    assert!(
        generated.contains("non_upper_case_globals"),
        "lower-case consts need the lint allowed on their impl: {generated}"
    );
}

#[test]
fn column_const_follows_a_renamed_column_and_keeps_the_field_name() {
    let generated = column_const_expansion(
        quote! { table = "articles" },
        quote! {
            pub struct Article {
                #[id]
                pub id: i64,
                #[diesel(column_name = headline)]
                pub title: String,
            }
        },
    );
    assert!(
        generated.contains("pub const title : articles :: headline = articles :: headline ;"),
        "the const takes the field name and aliases the renamed column: {generated}"
    );
}

#[test]
fn column_const_keeps_a_raw_identifier() {
    let generated = column_const_expansion(
        TokenStream::new(),
        quote! {
            pub struct Item {
                #[id]
                pub id: i64,
                pub r#type: String,
            }
        },
    );
    assert!(
        generated.contains("pub const r#type : items :: r#type = items :: r#type ;"),
        "a raw field gives a raw const and a raw column: {generated}"
    );
}

#[test]
fn column_consts_false_emits_no_column_consts() {
    let generated = column_const_expansion(
        quote! { column_consts = false },
        quote! {
            pub struct Post {
                #[id]
                pub id: i64,
                pub votes: i64,
            }
        },
    );
    assert!(
        !generated.contains("pub const votes"),
        "`column_consts = false` opts out: {generated}"
    );
}

#[test]
fn column_consts_argument_parses_true_and_false_and_refuses_other_values() {
    let on = parse_attr_args(quote! { column_consts = true }).expect("true parses");
    assert!(on.column_consts);
    let off = parse_attr_args(quote! { column_consts = false }).expect("false parses");
    assert!(!off.column_consts);
    let default = parse_attr_args(TokenStream::new()).expect("empty parses");
    assert!(default.column_consts, "column consts are on by default");
    let err = parse_attr_args(quote! { column_consts = "no" }).expect_err("a string is refused");
    assert!(err.to_string().contains("true"), "{err}");
}

#[test]
fn a_field_with_a_reserved_name_gets_no_column_const() {
    let generated = column_const_expansion(
        TokenStream::new(),
        quote! {
            pub struct Employee {
                #[id]
                pub id: i64,
                pub dependents: i32,
                pub factory: String,
                pub counter_caches: i32,
                pub votes: i64,
            }
        },
    );
    // `Employee::dependents()` and `Employee::factory()` are framework items.
    for reserved in ["dependents", "factory", "counter_caches"] {
        assert!(
            !generated.contains(&format!("pub const {reserved} :")),
            "`{reserved}` is reserved: {generated}"
        );
    }
    assert!(generated.contains("pub const votes :"), "{generated}");
}

#[test]
fn an_etag_field_on_a_lock_version_model_gets_no_column_const() {
    let generated = column_const_expansion(
        TokenStream::new(),
        quote! {
            pub struct Feed {
                #[id]
                pub id: i64,
                pub etag: Option<String>,
                #[lock_version]
                pub lock_version: i32,
            }
        },
    );
    // `Feed::etag()` is generated for the lock version. A const of that name
    // is a second definition (E0592).
    assert!(generated.contains("pub fn etag"), "{generated}");
    assert!(!generated.contains("pub const etag :"), "{generated}");
}

#[test]
fn every_reserved_const_name_is_sorted_and_unique() {
    let names = super::columns::RESERVED_CONST_NAMES;
    let mut sorted = names.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted, names, "keep the list sorted and unique");
}

#[test]
fn no_column_const_skips_one_field_and_keeps_the_others() {
    let generated = column_const_expansion(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #[no_column_const]
                pub role: String,
                pub email: String,
            }
        },
    );
    assert!(
        !generated.contains("pub const role :"),
        "`#[no_column_const]` skips its field: {generated}"
    );
    assert!(generated.contains("pub const email :"), "{generated}");
    assert!(generated.contains("pub const id :"), "{generated}");
}

#[test]
fn no_column_const_never_reaches_the_diesel_derives() {
    let generated = column_const_expansion(
        TokenStream::new(),
        quote! {
            pub struct User {
                #[id]
                pub id: i64,
                #[no_column_const]
                pub role: String,
            }
        },
    );
    assert!(
        !generated.contains("no_column_const"),
        "the marker is stripped from every emitted struct: {generated}"
    );
}

fn searchable_weight_error(weight: &str) -> String {
    model_macro(
        TokenStream::new(),
        quote! {
            #[searchable]
            pub struct Post {
                #[id]
                pub id: i64,
                #[searchable(weight = #weight)]
                pub title: String,
            }
        },
    )
    .to_string()
}

#[test]
fn searchable_weight_must_be_one_of_a_to_d() {
    assert!(
        searchable_weight_error("AB").contains("must be a single character"),
        "two characters"
    );
    assert!(
        searchable_weight_error("").contains("must be a single character"),
        "no character"
    );
    assert!(
        searchable_weight_error("E").contains("must be A, B, C, or D"),
        "out of range"
    );
    let ok = searchable_weight_error("B");
    assert!(!ok.contains("compile_error"), "{ok}");
}

#[test]
fn can_set_tenant_id_writes_the_field_only_when_the_model_has_one() {
    let with = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Note {
                #[id]
                pub id: i64,
                pub tenant_id: String,
            }
        },
    )
    .to_string();
    assert!(
        with.contains(
            "fn set_tenant_id (& mut self , t : :: std :: string :: String) { self . tenant_id ="
        ),
        "{with}"
    );
    let without = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Note {
                #[id]
                pub id: i64,
            }
        },
    )
    .to_string();
    assert!(
        without.contains("fn set_tenant_id (& mut self , _t : :: std :: string :: String) { }"),
        "{without}"
    );
}

fn tenant_model(ty: &TokenStream, attrs: &TokenStream, field_attrs: &TokenStream) -> String {
    let input: TokenStream = quote! {
        #attrs
        pub struct Note {
            #[id]
            pub id: i64,
            #field_attrs
            pub tenant_id: #ty,
        }
    };
    model_macro(quote! {}, input).to_string()
}

#[test]
fn a_string_tenant_id_calls_the_deprecated_marker() {
    for ty in [
        quote! { String },
        quote! { Option<String> },
        quote! { std::string::String },
    ] {
        let expanded = tenant_model(&ty, &quote! {}, &quote! {});
        assert!(
            expanded.contains("string_tenant_id_field"),
            "{ty}: {expanded}"
        );
        assert!(!expanded.contains("allow (deprecated)"), "{ty}: {expanded}");
    }
}

#[test]
fn a_typed_or_non_string_tenant_id_is_not_deprecated() {
    for ty in [
        quote! { TenantId },
        quote! { Option<autumn_web::tenancy::TenantId> },
        quote! { i64 },
    ] {
        let expanded = tenant_model(&ty, &quote! {}, &quote! {});
        assert!(
            !expanded.contains("string_tenant_id_field"),
            "{ty}: {expanded}"
        );
    }
}

#[test]
fn allow_deprecated_on_the_struct_or_the_field_silences_the_marker() {
    let allow = quote! { #[allow(deprecated)] };
    for (attrs, field_attrs) in [(allow.clone(), quote! {}), (quote! {}, allow)] {
        let expanded = tenant_model(&quote! { String }, &attrs, &field_attrs);
        let marker = expanded
            .find("string_tenant_id_field")
            .expect("the marker is still emitted");
        let before = &expanded[..marker];
        let const_at = before.rfind("const _").expect("a const item");
        assert!(
            before[..const_at]
                .trim_end()
                .ends_with("# [allow (deprecated)]"),
            "{expanded}"
        );
    }
}

/// Only a plain `Option` column of `NewX` is defaultable. Any other column
/// keeps diesel from caching the INSERT for no reason.
#[test]
fn only_a_plain_option_column_treats_none_as_the_default() {
    let generated = model_macro(
        TokenStream::new(),
        quote! {
            pub struct Note {
                #[id]
                pub id: i64,
                pub title: String,
                pub flavor: Option<String>,
                pub due_at: Option<autumn_web::time::Timestamp>,
            }
        },
    )
    .to_string();
    let start = generated.find("pub struct NewNote").expect("NewNote");
    let end = start + generated[start..].find('}').expect("end of NewNote");
    assert!(
        generated[..start].ends_with(
            "# [diesel (table_name = notes)] # [diesel (treat_none_as_default_value = false)] "
        ),
        "{}",
        &generated[..start]
    );
    let fields = &generated[start..end];
    assert_eq!(fields.matches("treat_none_as_default_value").count(), 1);
    assert!(
        fields.contains("# [diesel (treat_none_as_default_value = true)] pub flavor"),
        "{fields}"
    );
}

#[test]
fn a_type_from_a_macro_is_still_an_option_to_diesel() {
    let ty: syn::Type = syn::parse_quote!(Option<String>);
    let group = proc_macro2::Group::new(proc_macro2::Delimiter::None, quote! { Option<String> });
    let grouped: syn::Type = syn::parse_quote!(#group);
    assert!(matches!(grouped, syn::Type::Group(_)));
    assert!(is_diesel_option(&ty));
    assert!(is_diesel_option(&grouped));
    assert!(!is_diesel_option(&syn::parse_quote!((String))));
}
