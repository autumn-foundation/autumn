//! `#[patch_input]` attribute macro implementation.
//!
//! It adds the serde attributes a `Patch<T>` field needs to every such field
//! of a struct. See `autumn_macros_support::patch` for the attributes.

use autumn_macros_support::patch::{SerdeParts, is_patch_type, missing_patch_attr};
use proc_macro2::TokenStream;
use quote::ToTokens as _;
use syn::{Data, DeriveInput, Fields};

/// Expands `#[patch_input]` on `item`.
///
/// On an error it also emits `item` unchanged, so that the error does not
/// cause more errors where the struct is used.
pub fn patch_input_macro(attr: TokenStream, item: TokenStream) -> TokenStream {
    expand(attr, item.clone()).unwrap_or_else(|err| {
        let mut out = err.into_compile_error();
        out.extend(item);
        out
    })
}

fn expand(attr: TokenStream, item: TokenStream) -> syn::Result<TokenStream> {
    if !attr.is_empty() {
        return Err(syn::Error::new_spanned(
            attr,
            "`#[patch_input]` takes no arguments",
        ));
    }
    let mut input: DeriveInput = syn::parse2(item)?;
    // An attribute macro sees only the attributes below it. If no serde
    // derive is there, the derive already ran on the unchanged struct.
    if !derives_serde(&input.attrs) {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "put `#[patch_input]` above `#[derive(Serialize, Deserialize)]`; \
             a derive above it does not see the attributes it adds",
        ));
    }
    let Data::Struct(data) = &mut input.data else {
        return Err(not_named_struct(&input.ident));
    };
    let Fields::Named(fields) = &mut data.fields else {
        return Err(not_named_struct(&input.ident));
    };
    // A container `default` already gives each absent field its value.
    let container_default = SerdeParts::read(&input.attrs).default;
    let mut found = false;
    for field in fields.named.iter_mut().filter(|f| is_patch_type(&f.ty)) {
        found = true;
        let mut has = SerdeParts::read(&field.attrs);
        has.default |= container_default;
        if let Some(extra) = missing_patch_attr(has) {
            field.attrs.push(syn::parse_quote! { #extra });
        }
    }
    if !found {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`#[patch_input]` found no `Patch<T>` field; it does not see a type alias",
        ));
    }
    Ok(input.into_token_stream())
}

/// Returns `true` when a `derive` attribute names `Serialize` or `Deserialize`,
/// bare or below a `serde` path.
fn derives_serde(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .filter(|a| a.path().is_ident("derive"))
        .filter_map(|a| {
            a.parse_args_with(
                syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
            )
            .ok()
        })
        .flatten()
        .any(|path| {
            let names: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
            names.split_last().is_some_and(|(last, head)| {
                (last == "Serialize" || last == "Deserialize")
                    && (head.is_empty() || head == ["serde"])
            })
        })
}

fn not_named_struct(ident: &syn::Ident) -> syn::Error {
    syn::Error::new_spanned(
        ident,
        "`#[patch_input]` applies to a struct with named fields",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    fn run(item: TokenStream) -> String {
        patch_input_macro(TokenStream::new(), item).to_string()
    }

    const BOTH: &str =
        "# [serde (default , skip_serializing_if = \"::autumn_web::hooks::Patch::is_unchanged\")]";

    #[test]
    fn every_patch_field_gets_both_attributes() {
        let out = run(quote! {
            #[derive(Deserialize)]
            pub struct EditPost {
                pub title: Patch<String>,
                pub body: autumn_web::hooks::Patch<Option<String>>,
                pub note: String,
            }
        });
        assert_eq!(out.matches(BOTH).count(), 2, "{out}");
        assert!(out.contains("pub note : String"), "{out}");
        assert!(
            !out.contains("# [serde (default , skip_serializing_if = \"::autumn_web::hooks::Patch::is_unchanged\")] pub note"),
            "a plain field is not changed: {out}"
        );
    }

    #[test]
    fn other_attributes_and_generics_are_kept() {
        let out = run(quote! {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            pub struct Edit<T> where T: Clone {
                /// The title.
                #[serde(rename = "t")]
                pub title: Patch<T>,
            }
        });
        assert!(out.contains("# [derive (Deserialize)]"), "{out}");
        assert!(out.contains("rename_all = \"camelCase\""), "{out}");
        assert!(out.contains("rename = \"t\""), "{out}");
        assert!(out.contains("where T : Clone"), "{out}");
        assert!(out.contains(BOTH), "{out}");
    }

    #[test]
    fn existing_default_is_not_repeated() {
        let out = run(quote! {
            #[derive(serde::Deserialize)]
            pub struct Edit {
                #[serde(default)]
                pub title: Patch<String>,
            }
        });
        assert_eq!(out.matches("default").count(), 1, "{out}");
        assert!(out.contains("skip_serializing_if"), "{out}");
    }

    #[test]
    fn enum_is_refused() {
        let out = run(quote! { #[derive(Deserialize)] pub enum Edit { A } });
        assert!(out.contains("compile_error"), "{out}");
        assert!(out.contains("struct with named fields"), "{out}");
    }

    #[test]
    fn tuple_struct_is_refused() {
        let out = run(quote! { #[derive(Deserialize)] pub struct Edit(Patch<String>); });
        assert!(out.contains("compile_error"), "{out}");
        assert!(out.contains("struct with named fields"), "{out}");
    }

    #[test]
    fn struct_without_patch_field_is_refused() {
        let out = run(quote! {
            #[derive(Serialize)]
            pub struct Edit {
                pub title: MaybeTitle,
            }
        });
        assert!(out.contains("compile_error"), "{out}");
        assert!(out.contains("no `Patch<T>` field"), "{out}");
    }

    #[test]
    fn struct_without_serde_derive_below_is_refused() {
        for item in [
            quote! { pub struct Edit { pub title: Patch<String> } },
            quote! { #[derive(Debug, Clone)] pub struct Edit { pub title: Patch<String> } },
        ] {
            let out = run(item);
            assert!(out.contains("compile_error"), "{out}");
            assert!(
                out.contains("above `#[derive(Serialize, Deserialize)]`"),
                "{out}"
            );
        }
    }

    #[test]
    fn container_default_is_respected() {
        let out = run(quote! {
            #[derive(Deserialize)]
            #[serde(default)]
            pub struct Edit { pub title: Patch<String> }
        });
        assert!(
            out.contains("# [serde (skip_serializing_if"),
            "only the skip is added: {out}"
        );
        assert_eq!(out.matches("default").count(), 1, "{out}");
    }

    #[test]
    fn only_serde_derives_count() {
        for derive in [
            quote!(serde::Serialize),
            quote!(::serde::Deserialize),
            quote!(Deserialize),
        ] {
            let out =
                run(quote! { #[derive(#derive)] pub struct Edit { pub title: Patch<String> } });
            assert!(!out.contains("compile_error"), "{derive}: {out}");
        }
        let out =
            run(quote! { #[derive(rkyv::Serialize)] pub struct Edit { pub title: Patch<String> } });
        assert!(
            out.contains("above `#[derive(Serialize, Deserialize)]`"),
            "{out}"
        );
    }

    #[test]
    fn error_keeps_the_struct() {
        let out = run(quote! { pub struct Edit { pub title: MaybeTitle } });
        assert!(out.contains("pub struct Edit"), "{out}");
    }

    #[test]
    fn arguments_are_refused() {
        let out = patch_input_macro(
            quote! { strict },
            quote! { pub struct Edit { pub title: Patch<String> } },
        )
        .to_string();
        assert!(out.contains("compile_error"), "{out}");
        assert!(out.contains("takes no arguments"), "{out}");
    }
}
