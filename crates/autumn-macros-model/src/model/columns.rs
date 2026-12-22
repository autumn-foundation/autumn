//! Column names, primary keys and translatable items.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use autumn_macros_support::schema::has_attr;

/// The part of a crate version that must match for two versions to be
/// compatible. It is the major version. Before 1.0 it is `0.minor`. Before 0.1
/// it is `0.0.patch`. A prerelease matches only the same exact version, so it
/// is the full version.
pub(super) fn compat_version(major: &str, minor: &str, patch: &str, pre: &str) -> String {
    match (major, minor) {
        _ if !pre.is_empty() => format!("{major}.{minor}.{patch}-{pre}"),
        ("0", "0") => format!("0.0.{patch}"),
        ("0", _) => format!("0.{minor}"),
        _ => major.to_string(),
    }
}

/// [`compat_version`] of the crate in compilation. Cargo sets these variables
/// for the defining crate. The macro runs in that compilation.
pub(super) fn classified_compat_version() -> String {
    let var = |name| std::env::var(name).unwrap_or_default();
    let number = |name| std::env::var(name).unwrap_or_else(|_| "0".to_string());
    compat_version(
        &number("CARGO_PKG_VERSION_MAJOR"),
        &number("CARGO_PKG_VERSION_MINOR"),
        &number("CARGO_PKG_VERSION_PATCH"),
        &var("CARGO_PKG_VERSION_PRE"),
    )
}

/// An identifier's name with any raw-identifier prefix removed (`r#type` ->
/// `type`), matching the DB column and the key callers pass to the
/// field-name-driven accessors.
pub(super) fn unraw_ident(ident: &syn::Ident) -> String {
    let raw = ident.to_string();
    raw.strip_prefix("r#").unwrap_or(&raw).to_owned()
}

/// Whether a field is the framework's tenant discriminator: the model macro
/// keys tenant scoping off a field named `tenant_id`, wherever it appears.
pub(super) fn is_tenant_id_field(field: &syn::Field) -> bool {
    field.ident.as_ref().is_some_and(|i| i == "tenant_id")
}

/// A deprecation warning, at the field type, for a `tenant_id: String` or
/// `tenant_id: Option<String>` field. `#[allow(deprecated)]` on the struct
/// or on the field turns it off.
pub(super) fn string_tenant_id_deprecation<'a>(
    outer_attrs: &[syn::Attribute],
    fields: impl IntoIterator<Item = &'a syn::Field>,
) -> proc_macro2::TokenStream {
    let Some(field) = fields
        .into_iter()
        .find(|f| is_tenant_id_field(f) && is_string_or_option_string(&f.ty))
    else {
        return proc_macro2::TokenStream::new();
    };
    let allow = outer_attrs
        .iter()
        .chain(&field.attrs)
        .any(allows_deprecated)
        .then(|| quote::quote! { #[allow(deprecated)] });
    let call = quote::quote_spanned! { syn::spanned::Spanned::span(&field.ty) =>
        ::autumn_web::__private::string_tenant_id_field()
    };
    quote::quote! {
        #allow
        const _: () = #call;
    }
}

fn allows_deprecated(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("allow")
        && attr
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|lints| lints.iter().any(|lint| lint.is_ident("deprecated")))
}

/// Whether `ty` is `String` or `Option<String>`, by the last path segment.
fn is_string_or_option_string(ty: &syn::Type) -> bool {
    let syn::Type::Path(tp) = ty else {
        return false;
    };
    let Some(last) = tp.path.segments.last() else {
        return false;
    };
    if last.ident == "String" {
        return true;
    }
    if last.ident != "Option" {
        return false;
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return false;
    };
    matches!(
        args.args.first(),
        Some(syn::GenericArgument::Type(syn::Type::Path(inner)))
            if inner.path.segments.last().is_some_and(|s| s.ident == "String")
    )
}

/// Whether a field is the framework's soft-delete marker, `deleted_at`.
pub(super) fn is_deleted_at_field(field: &syn::Field) -> bool {
    field.ident.as_ref().is_some_and(|i| i == "deleted_at")
}

/// Whether a field carries `#[diesel(column_name = ...)]`, which renames the
/// database column out from under the Rust field name.
pub(super) fn field_has_diesel_column_name(field: &syn::Field) -> bool {
    diesel_column_name(field).is_some()
}

/// The database column a field's `#[diesel(column_name = ...)]` names, when it
/// carries one. Diesel accepts both spellings, `column_name = revision` and
/// `column_name = "revision"`, and so does this.
///
/// A `column_name` whose value is neither is still reported, as an empty name:
/// this is a detector, not a validator (Diesel's own derive reports malformed
/// input with a better message), and a caller asking "is this field renamed?"
/// must not answer "no" because the rename did not parse.
pub(super) fn diesel_column_name(field: &syn::Field) -> Option<String> {
    let mut found = None;
    for attr in field.attrs.iter().filter(|a| a.path().is_ident("diesel")) {
        // Swallow any parse error, for the reason above.
        let _ = attr.parse_nested_meta(|meta| {
            let value = meta
                .value()
                .and_then(syn::parse::ParseBuffer::parse::<syn::Expr>);
            if meta.path.is_ident("column_name") {
                let name = match value {
                    Ok(syn::Expr::Path(path)) => {
                        path.path.get_ident().map(unraw_ident).unwrap_or_default()
                    }
                    Ok(syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(lit),
                        ..
                    })) => lit.value(),
                    _ => String::new(),
                };
                found = Some(name);
            }
            Ok(())
        });
    }
    found
}

/// The model's `#[id]` field. With none, callers keep the historical `id`.
pub(super) fn primary_key_field<'a>(
    fields: impl IntoIterator<Item = &'a syn::Field>,
) -> Option<&'a syn::Field> {
    fields.into_iter().find(|f| has_attr(f, "id"))
}

/// A Rust identifier for a SQL column name: the plain identifier, or the raw
/// form (`r#type`) when the name is a Rust keyword, so a column recovered as an
/// unrawed string can be spliced back into a `diesel::table!` or path.
pub(super) fn column_ident(name: &str) -> syn::Ident {
    syn::parse_str::<syn::Ident>(name)
        .unwrap_or_else(|_| syn::Ident::new_raw(name, proc_macro2::Span::call_site()))
}

/// The physical primary-key column for generated SQL: the `#[id]` field's
/// `#[diesel(column_name)]` when present, else the (unrawed) Rust field name,
/// else the historical `"id"` default.
///
/// `#[votable]` and `#[commentable]` resolve the key on the model itself, so —
/// unlike the child-side counter-cache/derivation maintenance, which cannot
/// see the parent's fields and takes an explicit `parent_pk` override (#2662)
/// — they must honor a renamed `#[id]` here rather than splicing the Rust
/// field name into SQL. With no rename the result equals the old spelling, so
/// existing expansions are byte-for-byte unchanged.
///
/// Limitation: `column_name` names Diesel's *schema identifier*, which is the
/// SQL column unless `schema.rs` maps it with `#[sql_name = "…"]` (Diesel
/// emits one only for a column that is not a valid Rust identifier). The
/// macro cannot see `schema.rs`, so such a primary key is unsupported by
/// `#[votable]` / `#[commentable]`; the guides document it.
pub(super) fn physical_pk_column(pk_field: Option<&syn::Field>) -> String {
    pk_field
        .and_then(|field| {
            diesel_column_name(field).or_else(|| field.ident.as_ref().map(unraw_ident))
        })
        .unwrap_or_else(|| "id".to_owned())
}

/// The table column of a field: its `#[diesel(column_name)]`, else its
/// (unrawed) Rust name.
pub(super) fn physical_column(field: &syn::Field) -> String {
    physical_pk_column(Some(field))
}

/// Build the `impl` block a model's `#[translatable]` fields contribute:
/// per-field accessors plus the field-name-keyed surface an app renders a
/// "needs translation" affordance from (issue #1384 AC5).
///
/// Returns an empty token stream when the model has no translatable field, so
/// a model that never opts in expands byte-for-byte as before.
pub(super) fn emit_translatable_items(model: &syn::Ident, fields: &[&syn::Ident]) -> TokenStream {
    if fields.is_empty() {
        return quote! {};
    }
    // Strip the raw-identifier prefix (the house idiom, see `pascal_case`):
    // `Ident`'s `Display` keeps `r#`, so a `#[translatable] pub r#type:
    // Translated` field would be keyed as `"r#type"` — a name no `SELECT`
    // resolves and no caller of `available_locales("type")` would ever pass.
    let names: Vec<String> = fields.iter().map(|f| unraw_ident(f)).collect();
    let per_field = fields.iter().map(|ident| {
        let name = ident.to_string();
        let localized = format_ident!("{}_localized", ident);
        let in_locale = format_ident!("{}_in", ident);
        let setter = format_ident!("set_{}", ident);
        let locales = format_ident!("{}_locales", ident);
        let is_translated = format_ident!("{}_is_translated", ident);
        let doc_localized = format!(
            "`{name}` resolved against the request's active locale, walking the \
             configured fallback chain on miss. `None` once the chain is exhausted."
        );
        let doc_in =
            format!("`{name}` resolved against an explicit locale, then the fallback chain.");
        let doc_set = format!(
            "Store `value` as `{name}`'s translation for `locale`, leaving every other \
             locale untouched."
        );
        let doc_locales = format!("Every locale `{name}` has been translated into, in tag order.");
        let doc_is_translated = format!("Whether `{name}` has its own translation for `locale`.");
        quote! {
            #[doc = #doc_localized]
            #[must_use]
            pub fn #localized(&self) -> ::core::option::Option<&str> {
                self.#ident.resolve()
            }

            #[doc = #doc_in]
            #[must_use]
            pub fn #in_locale(&self, locale: &str) -> ::core::option::Option<&str> {
                self.#ident.resolve_in(locale)
            }

            #[doc = #doc_set]
            pub fn #setter(
                &mut self,
                locale: impl ::core::convert::Into<::std::string::String>,
                value: impl ::core::convert::Into<::std::string::String>,
            ) -> &mut Self {
                self.#ident.set(locale, value);
                self
            }

            #[doc = #doc_locales]
            #[must_use]
            pub fn #locales(&self) -> ::std::vec::Vec<&str> {
                self.#ident.available_locales()
            }

            #[doc = #doc_is_translated]
            #[must_use]
            pub fn #is_translated(&self, locale: &str) -> bool {
                self.#ident.is_translated(locale)
            }
        }
    });
    let match_arms = fields.iter().zip(names.iter()).map(|(ident, name)| {
        quote! { #name => ::core::option::Option::Some(&self.#ident), }
    });
    quote! {
        impl #model {
            #(#per_field)*

            /// Field names on this model declared `#[translatable]`.
            #[must_use]
            pub const fn translatable_fields() -> &'static [&'static str] {
                Self::__AUTUMN_TRANSLATABLE_COLUMNS
            }

            /// The raw per-locale container for `field`, or `None` when the
            /// model has no translatable field by that name.
            #[must_use]
            pub fn translated(
                &self,
                field: &str,
            ) -> ::core::option::Option<&::autumn_web::i18n::Translated> {
                match field {
                    #(#match_arms)*
                    _ => ::core::option::Option::None,
                }
            }

            /// Which locales `field` has been translated into — the
            /// "needs translation" affordance. Empty for an unknown field.
            #[must_use]
            pub fn available_locales(&self, field: &str) -> ::std::vec::Vec<&str> {
                self.translated(field)
                    .map(::autumn_web::i18n::Translated::available_locales)
                    .unwrap_or_default()
            }

            /// Whether `field` has its own translation for `locale`.
            #[must_use]
            pub fn is_translated(&self, field: &str, locale: &str) -> bool {
                self.translated(field)
                    .is_some_and(|t| t.is_translated(locale))
            }

            /// `field` resolved against the request's active locale.
            #[must_use]
            pub fn localized(&self, field: &str) -> ::core::option::Option<&str> {
                self.translated(field)
                    .and_then(::autumn_web::i18n::Translated::resolve)
            }
        }
    }
}

/// Names that Autumn macros define or call on the model type.
///
/// A column const with one of these names clashes with the framework item,
/// or hides it from a `Model::name(..)` call in generated code. The macro
/// emits no const for such a field. The field keeps its `table::column`.
/// A name that starts with `__` is reserved too.
pub(super) const RESERVED_CONST_NAMES: &[&str] = &[
    "add_comment",
    "as_returning",
    "as_select",
    "available_locales",
    "collaborative",
    "collaborative_fields",
    "collaborative_mut",
    "comment_thread",
    "commentable_spec",
    "counter_caches",
    "dependents",
    "etag",
    "factory",
    "is_translated",
    "load_associations",
    "localized",
    "preload",
    "schema_name",
    "translatable_fields",
    "translated",
];

/// Return true when a column const may have this field name.
fn const_name_is_free(name: &str) -> bool {
    !name.starts_with("__") && !RESERVED_CONST_NAMES.contains(&name)
}

/// Build the typed column consts of a model: one associated const per field,
/// named after the field, whose value is the Diesel column.
///
/// `impl Post { pub const votes: posts::votes = posts::votes; }` lets a query
/// say `Post::votes.gt(100)`. The const is the Diesel column itself, so the
/// Diesel DSL type-checks it and no new expression type exists. A renamed
/// field (`#[diesel(column_name = ...)]`) keeps the field name. Its const is
/// the renamed column. A field with a reserved name gets no const (see
/// [`RESERVED_CONST_NAMES`]). A field with `#[no_column_const]` gets no
/// const either. Use it when an inherent item has the name of the field.
///
/// Returns an empty token stream when `enabled` is false
/// (`#[model(column_consts = false)]`).
pub(super) fn emit_column_consts(
    model: &syn::Ident,
    table: &syn::Ident,
    fields: &[&syn::Field],
    enabled: bool,
) -> TokenStream {
    if !enabled {
        return quote! {};
    }
    let consts = fields.iter().filter_map(|field| {
        let name = field.ident.as_ref()?;
        let bare = unraw_ident(name);
        if !const_name_is_free(&bare) || has_attr(field, "no_column_const") {
            return None;
        }
        let column = column_ident(&physical_column(field));
        let doc = format!("The `{bare}` column, for typed queries.");
        Some(quote! {
            #[doc = #doc]
            pub const #name: #table::#column = #table::#column;
        })
    });
    quote! {
        #[allow(non_upper_case_globals, clippy::allow_attributes)]
        impl #model {
            #(#consts)*
        }
    }
}
