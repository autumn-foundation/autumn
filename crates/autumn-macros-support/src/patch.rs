//! Serde attributes for a `Patch<T>` field.
//!
//! A `Patch<T>` field needs two serde attributes:
//!
//! - `default`: an absent field decodes as `Patch::Unchanged`.
//! - `skip_serializing_if = "…::hooks::Patch::is_unchanged"`: an
//!   `Unchanged` field is absent on the wire, so it decodes as `Unchanged`
//!   again. Without it, `Unchanged` writes `null`, which decodes as `Clear`.
//!
//! `#[model]` and `#[patch_input]` both use [`patch_serde_attr`].

use proc_macro2::TokenStream;
use quote::quote;
use syn::meta::ParseNestedMeta;
use syn::{Attribute, Expr, PathArguments, Token, Type, token};

use crate::crate_path::{current_target, escaped_target_path_segment};

/// Returns `true` when the last path segment of `ty` is `Patch<…>`.
///
/// The check reads the syntax only. A type alias of `Patch<T>` returns `false`.
#[must_use]
pub fn is_patch_type(ty: &Type) -> bool {
    let Type::Path(path) = ty else {
        return false;
    };
    path.qself.is_none()
        && path.path.segments.last().is_some_and(|last| {
            last.ident == "Patch"
                && matches!(&last.arguments, PathArguments::AngleBracketed(args) if args.args.len() == 1)
        })
}

/// Returns the `#[serde(…)]` attribute a `Patch<T>` field still needs.
///
/// `attrs` are the field's own attributes. See [`missing_patch_attr`].
#[must_use]
pub fn patch_serde_attr(attrs: &[Attribute]) -> Option<TokenStream> {
    missing_patch_attr(SerdeParts::read(attrs))
}

/// Returns the `#[serde(…)]` attribute that adds the parts `has` does not have:
///
/// - `default`, unless `has.default`.
/// - `skip_serializing_if`, unless `has.skip_serializing`.
///
/// Returns `None` when `has` has both parts.
#[must_use]
pub fn missing_patch_attr(has: SerdeParts) -> Option<TokenStream> {
    let default = (!has.default).then(|| quote! { default });
    let skip = (!has.skip_serializing).then(|| {
        let root = escaped_target_path_segment(&current_target());
        let path = format!("::{root}::hooks::Patch::is_unchanged");
        quote! { skip_serializing_if = #path }
    });
    let parts: Vec<TokenStream> = default.into_iter().chain(skip).collect();
    (!parts.is_empty()).then(|| quote! { #[serde(#(#parts),*)] })
}

/// The serde parts that a field or a struct already has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SerdeParts {
    /// `default` or `default = "…"`.
    pub default: bool,
    /// `skip`, `skip_serializing` or `skip_serializing_if = "…"`.
    pub skip_serializing: bool,
    /// `skip` or `skip_deserializing`. serde never reads such a field.
    pub skip_deserializing: bool,
}

impl SerdeParts {
    /// Reads the `#[serde(…)]` attributes in `attrs`, also those inside a
    /// `#[cfg_attr(…, serde(…))]`.
    ///
    /// An attribute that does not parse adds nothing after the bad item.
    #[must_use]
    pub fn read(attrs: &[Attribute]) -> Self {
        let mut parts = Self::default();
        for attr in attrs {
            if attr.path().is_ident("serde") {
                let _ = attr.parse_nested_meta(|meta| parts.note(&meta));
            } else if attr.path().is_ident("cfg_attr") {
                let _ = attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("serde") {
                        meta.parse_nested_meta(|inner| parts.note(&inner))
                    } else {
                        skip_meta_rest(&meta)
                    }
                });
            }
        }
        parts
    }

    /// Records one serde item and consumes the rest of it.
    fn note(&mut self, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
        let path = &meta.path;
        if path.is_ident("default") {
            self.default = true;
        } else if path.is_ident("skip") {
            self.skip_serializing = true;
            self.skip_deserializing = true;
        } else if path.is_ident("skip_serializing") || path.is_ident("skip_serializing_if") {
            self.skip_serializing = true;
        } else if path.is_ident("skip_deserializing") {
            self.skip_deserializing = true;
        }
        skip_meta_rest(meta)
    }
}

/// Consumes the value or the nested list of one serde item, so that the
/// parse continues with the next item.
fn skip_meta_rest(meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
    if meta.input.peek(Token![=]) {
        let _: Expr = meta.value()?.parse()?;
    } else if meta.input.peek(token::Paren) {
        meta.parse_nested_meta(|inner| skip_meta_rest(&inner))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crate_path::set_target;
    use syn::parse_quote;

    fn attrs(field: &syn::Field) -> String {
        patch_serde_attr(&field.attrs).map_or_else(String::new, |ts| ts.to_string())
    }

    #[test]
    fn patch_type_is_found_by_last_segment() {
        assert!(is_patch_type(&parse_quote!(Patch<String>)));
        assert!(is_patch_type(&parse_quote!(hooks::Patch<i32>)));
        assert!(is_patch_type(&parse_quote!(
            ::autumn_web::hooks::Patch<Option<String>>
        )));
    }

    #[test]
    fn other_types_are_not_patch() {
        assert!(!is_patch_type(&parse_quote!(String)));
        assert!(!is_patch_type(&parse_quote!(Option<Patch<String>>)));
        assert!(!is_patch_type(&parse_quote!(Patch)));
        assert!(!is_patch_type(&parse_quote!(&'static str)));
    }

    #[test]
    fn bare_field_gets_default_and_skip() {
        let field: syn::Field = parse_quote!(pub title: Patch<String>);
        assert_eq!(
            attrs(&field),
            "# [serde (default , skip_serializing_if = \"::autumn_web::hooks::Patch::is_unchanged\")]"
        );
    }

    #[test]
    fn existing_default_is_kept() {
        let field: syn::Field = parse_quote!(#[serde(default)] pub title: Patch<String>);
        assert_eq!(
            attrs(&field),
            "# [serde (skip_serializing_if = \"::autumn_web::hooks::Patch::is_unchanged\")]"
        );
        let field: syn::Field =
            parse_quote!(#[serde(rename = "t", default = "my_default")] pub title: Patch<String>);
        assert!(!attrs(&field).contains("default"), "{}", attrs(&field));
    }

    #[test]
    fn existing_skip_is_kept() {
        for field in [
            parse_quote!(#[serde(skip_serializing)] pub a: Patch<String>),
            parse_quote!(#[serde(skip)] pub a: Patch<String>),
            parse_quote!(#[serde(skip_serializing_if = "always")] pub a: Patch<String>),
        ] {
            let field: syn::Field = field;
            assert_eq!(attrs(&field), "# [serde (default)]");
        }
    }

    #[test]
    fn complete_field_needs_nothing() {
        let field: syn::Field = parse_quote!(
            #[serde(default)]
            #[serde(skip_serializing_if = "Patch::is_unchanged")]
            pub title: Patch<String>
        );
        assert_eq!(attrs(&field), "");
    }

    #[test]
    fn nested_serde_lists_do_not_hide_later_items() {
        let field: syn::Field = parse_quote!(
            #[serde(bound(deserialize = "T: Deserialize<'de>"), default)]
            pub title: Patch<String>
        );
        assert!(!attrs(&field).contains("default ,"), "{}", attrs(&field));
    }

    #[test]
    fn serde_parts_read_struct_attributes() {
        let item: syn::ItemStruct = parse_quote!(
            #[derive(Deserialize)]
            #[serde(default, rename_all = "camelCase")]
            struct Edit {
                a: Patch<u8>,
            }
        );
        assert_eq!(
            SerdeParts::read(&item.attrs),
            SerdeParts {
                default: true,
                skip_serializing: false,
                skip_deserializing: false,
            }
        );
        let field: syn::Field = parse_quote!(#[serde(skip)] a: Patch<u8>);
        assert_eq!(
            SerdeParts::read(&field.attrs),
            SerdeParts {
                default: false,
                skip_serializing: true,
                skip_deserializing: true,
            }
        );
    }

    #[test]
    fn cfg_attr_serde_parts_are_read() {
        let field: syn::Field = parse_quote!(
            #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "f"))]
            #[cfg_attr(all(test, not(miri)), doc = "x")]
            a: Patch<u8>
        );
        assert_eq!(attrs(&field), "");
    }

    #[test]
    fn missing_attr_follows_the_given_parts() {
        let has = SerdeParts {
            default: true,
            ..SerdeParts::default()
        };
        assert_eq!(
            missing_patch_attr(has).map(|ts| ts.to_string()).as_deref(),
            Some("# [serde (skip_serializing_if = \"::autumn_web::hooks::Patch::is_unchanged\")]")
        );
    }

    #[test]
    fn renamed_crate_is_used_in_the_skip_path() {
        let _guard = set_target(Some("web"));
        let field: syn::Field = parse_quote!(pub title: Patch<String>);
        assert!(
            attrs(&field).contains("\"::web::hooks::Patch::is_unchanged\""),
            "{}",
            attrs(&field)
        );
    }
}
