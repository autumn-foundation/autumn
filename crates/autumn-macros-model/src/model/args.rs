//! `#[model(...)]` argument parsing and schema marker checks.

use proc_macro2::TokenStream;
use syn::parse::Parser as _;
use syn::{Field, LitStr};

use super::associations::option_inner;

/// Parsed `#[model(...)]` attribute arguments.
///
/// `managed` is a declarative-schema opt-in marker (#1975, Decision 4). It is
/// accepted and validated here, but has **zero effect on generated code** —
/// the marker is schema-authoritative for the CLI toolchain only; the codegen
/// side is wired in a later slice.
#[derive(Debug)]
pub(super) struct ModelArgs {
    /// Explicit `table = "..."` override, if any.
    pub(super) table: Option<String>,
    /// Whether the model opted into declarative-schema management via
    /// `#[model(managed)]`. Captured but intentionally unused by codegen.
    #[allow(dead_code)]
    pub(super) managed: bool,
    /// `schema = "<name>"`: the Postgres schema of the table. Tooling only.
    /// The `table!` module keeps its bare name.
    #[allow(dead_code)]
    pub(super) schema: Option<String>,
    /// `column_consts = false` turns off the typed column consts. The
    /// default is on.
    pub(super) column_consts: bool,
}

impl Default for ModelArgs {
    fn default() -> Self {
        Self {
            table: None,
            managed: false,
            schema: None,
            column_consts: true,
        }
    }
}

/// Process `#[model]`, `#[model(table = "...")]`, `#[model(schema = "...")]`,
/// `#[model(managed)]` and `#[model(column_consts = false)]` attribute
/// arguments.
pub(super) fn parse_attr_args(attr: TokenStream) -> syn::Result<ModelArgs> {
    let mut args = ModelArgs::default();
    if attr.is_empty() {
        return Ok(args);
    }

    syn::meta::parser(|meta| {
        if meta.path.is_ident("table") {
            let value: LitStr = meta.value()?.parse()?;
            let table = value.value();
            // Ident::new receives the original string, not a token stripped of trivia.
            if table.starts_with("r#")
                || !syn::parse_str::<syn::Ident>(&table).is_ok_and(|ident| ident == table.as_str())
            {
                return Err(syn::Error::new(
                    value.span(),
                    "`table` must be a valid Rust identifier without an `r#` prefix, e.g. `order_items`",
                ));
            }
            args.table = Some(table);
            Ok(())
        } else if meta.path.is_ident("managed") {
            // The required form is a bare `managed` path. Both `managed = <expr>`
            // and `managed(...)` are rejected with a clear message rather than
            // falling through to a generic `syn` parser error.
            if meta.input.peek(syn::Token![=]) || meta.input.peek(syn::token::Paren) {
                return Err(
                    meta.error("`managed` takes no value; write a bare `#[model(managed)]`")
                );
            }
            args.managed = true;
            Ok(())
        } else if meta.path.is_ident("schema") {
            let value: LitStr = meta.value()?.parse()?;
            let name = value.value();
            if name == "managed" {
                // Legacy spelling of the bare `managed` marker.
                args.managed = true;
            } else if autumn_schema_core::is_valid_schema_name(&name) {
                args.schema = Some(name);
            } else {
                return Err(syn::Error::new(
                    value.span(),
                    "`schema` must be a plain lower-case identifier that Postgres does not reserve, such as `schema = \"marketing\"`",
                ));
            }
            Ok(())
        } else if meta.path.is_ident("column_consts") {
            let value: syn::LitBool = meta.value()?.parse().map_err(|err| {
                syn::Error::new(err.span(), "`column_consts` takes `true` or `false`")
            })?;
            args.column_consts = value.value;
            Ok(())
        } else {
            Err(meta.error(
                "unsupported `#[model(...)]` argument; expected `table = \"...\"`, `schema = \"...\"`, `managed` or `column_consts = false`",
            ))
        }
    })
    .parse2(attr)?;

    Ok(args)
}

/// Validate the declarative-schema field markers `#[unique]` and
/// `#[references(...)]` (#1975).
///
/// These markers are schema-authoritative for the CLI toolchain (the slice-2
/// syn parser reads them from source text); the `#[model]` macro only needs to
/// **accept** them and reject malformed shapes with a clear, actionable error.
/// No FK/index codegen is produced here — the markers are validated then
/// stripped by [`user_attrs`], leaving generated code byte-for-byte unchanged.
///
/// Accepted shapes (mirroring `autumn-cli`'s `schema::parse`):
/// - `#[unique]` — a bare marker; any argument (`#[unique(...)]` / `#[unique =
///   ...]`) is an error.
/// - `#[references]` — bare; the target table is inferred from the field name.
/// - `#[references(table = "other_table")]` — an explicit target table.
/// - `#[references(on_delete = "...", on_update = "...")]` — a referential
///   action, one of [`REFERENCES_ACTION_VALUES`]. `set_null` and
///   `set_default` need an `Option<_>` field.
/// - `#[renamed_from("old_name")]` — one `snake_case` old column name.
pub(super) fn validate_field_schema_markers(field: &Field) -> syn::Result<()> {
    validate_model_renamed_from(&field.attrs)?;
    for attr in &field.attrs {
        if attr.path().is_ident("unique") {
            if !matches!(attr.meta, syn::Meta::Path(_)) {
                return Err(syn::Error::new_spanned(
                    attr,
                    "`#[unique]` takes no arguments; write a bare `#[unique]`",
                ));
            }
        } else if attr.path().is_ident("position") {
            // Bare marker only (issue #1358): the column name and optional
            // scope live in the generated `#[repository(..., position(column
            // = "...", scope = "..."))]` attribute, not here — this marker's
            // only job is excluding the field from `New{Model}`/`Update{Model}`
            // (see `excluded_from_new`), the same way `#[lock_version]` does.
            if !matches!(attr.meta, syn::Meta::Path(_)) {
                return Err(syn::Error::new_spanned(
                    attr,
                    "`#[position]` takes no arguments; write a bare `#[position]`",
                ));
            }
        } else if attr.path().is_ident("references") {
            // Bare `#[references]` is valid (target inferred from field name).
            if matches!(attr.meta, syn::Meta::Path(_)) {
                continue;
            }
            // Only the list form `#[references(...)]` carries arguments. A
            // name-value shape like `#[references = "accounts"]` would make
            // `parse_nested_meta` fail with a generic "expected attribute list"
            // error, so reject it here with an actionable message.
            if !matches!(attr.meta, syn::Meta::List(_)) {
                return Err(syn::Error::new_spanned(
                    attr,
                    "`#[references]` must be a bare attribute or have the form `#[references(table = \"...\")]`",
                ));
            }
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("table") {
                    let _value: LitStr = meta.value()?.parse()?;
                    Ok(())
                } else if meta.path.is_ident("on_delete") || meta.path.is_ident("on_update") {
                    let value: LitStr = meta.value()?.parse()?;
                    validate_references_action(&value, &field.ty)
                } else {
                    Err(meta.error(
                        "unsupported `#[references(...)]` argument; expected `table`, \
                         `on_delete` or `on_update`",
                    ))
                }
            })?;
        }
    }
    Ok(())
}

/// The `on_delete` / `on_update` values of `#[references(...)]`. Keep this list
/// equal to `autumn_schema_core::FOREIGN_KEY_ACTION_ATTR_VALUES`. A unit test
/// checks this.
pub(super) const REFERENCES_ACTION_VALUES: [&str; 5] = [
    "cascade",
    "restrict",
    "set_null",
    "set_default",
    "no_action",
];

/// Validate one `#[references]` action value on a field of type `ty`.
pub(super) fn validate_references_action(value: &LitStr, ty: &syn::Type) -> syn::Result<()> {
    let action = value.value();
    if !REFERENCES_ACTION_VALUES.contains(&action.as_str()) {
        let expected = REFERENCES_ACTION_VALUES
            .map(|v| format!("`{v}`"))
            .join(", ");
        return Err(syn::Error::new_spanned(
            value,
            format!("unknown foreign-key action `{action}`; expected one of {expected}"),
        ));
    }
    // A reference column has no default, so `set_default` also writes NULL.
    if matches!(action.as_str(), "set_null" | "set_default") && option_inner(ty).is_none() {
        return Err(syn::Error::new_spanned(
            value,
            format!("foreign-key action `{action}` needs an `Option<_>` field"),
        ));
    }
    Ok(())
}

/// Validate a struct-level `#[renamed_from("old_table")]` hint (#1975).
///
/// The hint is for the `autumn schema` toolchain only. The macro accepts it,
/// rejects a bad shape, and strips it. Codegen does not change.
pub(super) fn validate_model_renamed_from(attrs: &[syn::Attribute]) -> syn::Result<()> {
    let mut seen = false;
    for attr in attrs.iter().filter(|a| a.path().is_ident("renamed_from")) {
        if seen {
            return Err(syn::Error::new_spanned(
                attr,
                "use only one `#[renamed_from(\"old_name\")]` on an item",
            ));
        }
        seen = true;
        validate_renamed_from_shape(attr)?;
    }
    Ok(())
}

/// Validate one `#[renamed_from("old_name")]`: one string literal that is a
/// plain identifier (`[a-z_][a-z0-9_]*`, at most 63 bytes). Keep in sync with
/// `crates/autumn-cli/src/schema/rename.rs::is_plain_identifier`.
pub(super) fn validate_renamed_from_shape(attr: &syn::Attribute) -> syn::Result<()> {
    let error = || {
        syn::Error::new_spanned(
            attr,
            "write `#[renamed_from(\"old_name\")]` with one snake_case name: \
             start with a lowercase letter or `_`, then use lowercase letters, \
             digits and `_`, at most 63 bytes",
        )
    };
    let syn::Meta::List(list) = &attr.meta else {
        return Err(error());
    };
    let name = syn::parse2::<LitStr>(list.tokens.clone())
        .map_err(|_| error())?
        .value();
    let mut chars = name.chars();
    let plain = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= 63;
    if plain { Ok(()) } else { Err(error()) }
}
