//! Search language, shard key and `#[searchable]` fields.

/// Parse the struct-level language dictionary configuration from `#[searchable(language = "...")]`
pub(super) fn parse_model_searchable_lang(attrs: &[syn::Attribute]) -> syn::Result<Option<String>> {
    for attr in attrs {
        if attr.path().is_ident("searchable") {
            if matches!(attr.meta, syn::Meta::Path(_)) {
                return Ok(Some("simple".to_string()));
            }
            let mut lang = None;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("language") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    lang = Some(value.value());
                    Ok(())
                } else {
                    Err(meta.error("unsupported searchable attribute"))
                }
            })?;
            return Ok(Some(lang.unwrap_or_else(|| "simple".to_string())));
        }
    }
    Ok(None)
}

/// Parse `#[shard_key = "field_name"]` from struct-level outer attributes.
///
/// Returns `Some(field_name)` when the attribute is present, `None` otherwise.
/// The named field must exist on the model struct; validation happens after
/// `all_fields` is constructed in `model_macro`.
pub(super) fn parse_model_shard_key(attrs: &[syn::Attribute]) -> syn::Result<Option<String>> {
    for attr in attrs {
        if attr.path().is_ident("shard_key") {
            let syn::Meta::NameValue(ref nv) = attr.meta else {
                return Err(syn::Error::new_spanned(
                    attr,
                    "shard_key attribute requires a string value: #[shard_key = \"field\"]",
                ));
            };
            let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(ref lit_str),
                ..
            }) = nv.value
            else {
                return Err(syn::Error::new_spanned(
                    &nv.value,
                    "shard_key value must be a string literal",
                ));
            };
            return Ok(Some(lit_str.value()));
        }
    }
    Ok(None)
}

#[derive(Debug)]
pub(super) enum FieldSearchable {
    NotSearchable,
    SearchableDefault,
    SearchableWithWeight(String),
}

/// Field-level `#[searchable(...)]` configuration.
///
/// #842 introduced the weight; #1191 adds `embed`, which nominates the field
/// whose text is embedded for vector / "find similar" search. The two are
/// independent: `#[searchable(weight = "B", embed)]` both ranks the field at
/// weight B for keyword search and embeds it for k-NN search.
#[derive(Debug)]
pub(super) struct FieldSearchableConfig {
    pub(super) kind: FieldSearchable,
    pub(super) embed: bool,
}

/// Whether `ty` is a tenant id shape: `String`, `TenantId`, or an `Option`
/// of either. These are the shapes the tenancy path accepts for a
/// `tenant_id` column.
pub(super) fn is_tenant_id_shaped(ty: &syn::Type) -> bool {
    fn is_string(ty: &syn::Type) -> bool {
        matches!(ty, syn::Type::Path(tp) if tp.path.segments.last()
            .is_some_and(|s| s.ident == "String" || s.ident == "TenantId"))
    }
    if is_string(ty) {
        return true;
    }
    let syn::Type::Path(tp) = ty else {
        return false;
    };
    let Some(segment) = tp.path.segments.last() else {
        return false;
    };
    if segment.ident != "Option" {
        return false;
    }
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return false;
    };
    matches!(args.args.first(), Some(syn::GenericArgument::Type(inner)) if is_string(inner))
}

/// Parse the full field-level `#[searchable(weight = "...", embed)]` config.
pub(super) fn parse_field_searchable(field: &syn::Field) -> syn::Result<FieldSearchableConfig> {
    for attr in &field.attrs {
        if attr.path().is_ident("searchable") {
            if matches!(attr.meta, syn::Meta::Path(_)) {
                return Ok(FieldSearchableConfig {
                    kind: FieldSearchable::SearchableDefault,
                    embed: false,
                });
            }
            let mut weight = None;
            let mut embed = false;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("weight") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    weight = Some(value.value());
                    Ok(())
                } else if meta.path.is_ident("embed") {
                    if embed {
                        return Err(meta.error("duplicate `embed` in #[searchable(...)]"));
                    }
                    embed = true;
                    Ok(())
                } else {
                    Err(meta.error(
                        "unsupported field searchable attribute (expected `weight = \"A\"` or `embed`)",
                    ))
                }
            })?;
            return Ok(FieldSearchableConfig {
                kind: weight.map_or(
                    FieldSearchable::SearchableDefault,
                    FieldSearchable::SearchableWithWeight,
                ),
                embed,
            });
        }
    }
    Ok(FieldSearchableConfig {
        kind: FieldSearchable::NotSearchable,
        embed: false,
    })
}
