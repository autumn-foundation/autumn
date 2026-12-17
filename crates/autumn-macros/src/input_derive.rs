//! `#[derive(Input)]`: implements `SubmitAuthority` from `#[input(submit = …)]`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned as _;
use syn::{DeriveInput, Expr, ExprLit, Lit, Meta, Token};

/// The levels, for diagnostics.
const LEVELS: &str = "`public`, `secured`, `secured(\"role\", …)`, \
                      `authorize(\"action\", resource = Type)` or `unchecked, reason = \"…\"`";

/// One parsed level.
enum Level {
    Public,
    Secured(Vec<String>),
    Authorize { action: String, resource: syn::Path },
    Unchecked(String),
}

/// Expand `#[derive(Input)]`.
pub fn derive_input(input: TokenStream) -> TokenStream {
    let parsed: DeriveInput = match syn::parse2(input) {
        Ok(parsed) => parsed,
        Err(err) => return err.to_compile_error(),
    };
    match expand(&parsed) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error(),
    }
}

fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let level = parse_level(input)?;
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let level_tokens = match &level {
        Level::Public => quote! { ::autumn_web::input::SubmitLevel::Public },
        Level::Secured(roles) => quote! {
            ::autumn_web::input::SubmitLevel::Secured { roles: &[#(#roles),*] }
        },
        Level::Authorize { action, resource } => {
            let resource_name = last_segment(resource);
            quote! {
                ::autumn_web::input::SubmitLevel::Authorize {
                    action: #action,
                    resource: #resource_name,
                }
            }
        }
        Level::Unchecked(reason) => quote! {
            ::autumn_web::input::SubmitLevel::Unchecked { reason: #reason }
        },
    };
    // A misspelt resource fails here, not as a silent string mismatch.
    let resource_check = match &level {
        Level::Authorize { resource, .. } => quote! {
            const _: () = {
                let _ = ::core::marker::PhantomData::<#resource>;
            };
        },
        _ => quote! {},
    };
    Ok(quote! {
        #resource_check
        impl #impl_generics ::autumn_web::input::SubmitAuthority for #name #ty_generics #where_clause {
            const SUBMIT: ::autumn_web::input::SubmitLevel = #level_tokens;
        }
    })
}

fn last_segment(path: &syn::Path) -> String {
    path.segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default()
}

fn parse_level(input: &DeriveInput) -> syn::Result<Level> {
    let mut attrs = input.attrs.iter().filter(|a| a.path().is_ident("input"));
    let Some(attr) = attrs.next() else {
        return Err(syn::Error::new(
            input.ident.span(),
            format!(
                "`#[derive(Input)]` needs `#[input(submit = …)]` to say who may submit `{}`. \
                 Use {LEVELS}",
                input.ident
            ),
        ));
    };
    if let Some(extra) = attrs.next() {
        return Err(syn::Error::new_spanned(
            extra,
            "write one `#[input(…)]` attribute",
        ));
    }
    let metas = attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;

    let mut submit: Option<Expr> = None;
    let mut reason: Option<syn::LitStr> = None;
    for meta in metas {
        let Meta::NameValue(nv) = meta else {
            return Err(syn::Error::new_spanned(
                meta,
                "expected `submit = …` or `reason = \"…\"`",
            ));
        };
        if nv.path.is_ident("submit") {
            if submit.is_some() {
                return Err(syn::Error::new_spanned(nv, "`submit` is set twice"));
            }
            submit = Some(nv.value);
        } else if nv.path.is_ident("reason") {
            if reason.is_some() {
                return Err(syn::Error::new_spanned(nv, "`reason` is set twice"));
            }
            reason = Some(string_literal(
                &nv.value,
                "`reason` must be a string literal",
            )?);
        } else {
            return Err(syn::Error::new_spanned(
                &nv.path,
                "unknown key: use `submit = …` or `reason = \"…\"`",
            ));
        }
    }

    let Some(submit) = submit else {
        return Err(syn::Error::new(
            attr.span(),
            format!("`#[input]` needs `submit = …`. Use {LEVELS}"),
        ));
    };
    let level = parse_submit(&submit)?;

    match (&level, reason) {
        (Level::Unchecked(_), Some(reason)) => {
            if reason.value().trim().is_empty() {
                return Err(syn::Error::new_spanned(
                    reason,
                    "`reason` must not be blank: say which guard checks the caller",
                ));
            }
            Ok(Level::Unchecked(reason.value()))
        }
        (Level::Unchecked(_), None) => Err(syn::Error::new_spanned(
            submit,
            "`submit = unchecked` needs `reason = \"…\"`: say which guard checks the caller",
        )),
        (_, Some(reason)) => Err(syn::Error::new_spanned(
            reason,
            "`reason` applies only to `submit = unchecked`",
        )),
        (_, None) => Ok(level),
    }
}

fn parse_submit(expr: &Expr) -> syn::Result<Level> {
    match expr {
        Expr::Path(path) if path.path.is_ident("public") => Ok(Level::Public),
        Expr::Path(path) if path.path.is_ident("secured") => Ok(Level::Secured(Vec::new())),
        Expr::Path(path) if path.path.is_ident("unchecked") => Ok(Level::Unchecked(String::new())),
        Expr::Call(call) => {
            let Expr::Path(func) = call.func.as_ref() else {
                return Err(unknown_level(expr));
            };
            if func.path.is_ident("secured") {
                parse_roles(call)
            } else if func.path.is_ident("authorize") {
                parse_authorize(call)
            } else {
                Err(unknown_level(expr))
            }
        }
        _ => Err(unknown_level(expr)),
    }
}

fn parse_roles(call: &syn::ExprCall) -> syn::Result<Level> {
    if call.args.is_empty() {
        return Err(syn::Error::new_spanned(
            call,
            "list a role, for example `secured(\"admin\")`, or write `secured`",
        ));
    }
    let mut roles = Vec::new();
    for arg in &call.args {
        let role = string_literal(arg, "a role must be a string literal")?;
        if role.value().trim().is_empty() {
            return Err(syn::Error::new_spanned(role, "a role must not be blank"));
        }
        roles.push(role.value());
    }
    Ok(Level::Secured(roles))
}

fn parse_authorize(call: &syn::ExprCall) -> syn::Result<Level> {
    const SHAPE: &str = "write `authorize(\"action\", resource = Type)`";
    let mut args = call.args.iter();
    let (Some(action), Some(resource), None) = (args.next(), args.next(), args.next()) else {
        return Err(syn::Error::new_spanned(call, SHAPE));
    };
    let action = string_literal(action, SHAPE)?;
    if action.value().trim().is_empty() {
        return Err(syn::Error::new_spanned(
            action,
            "the action must not be blank",
        ));
    }
    let Expr::Assign(assign) = resource else {
        return Err(syn::Error::new_spanned(resource, SHAPE));
    };
    let is_resource_key =
        matches!(assign.left.as_ref(), Expr::Path(key) if key.path.is_ident("resource"));
    let Expr::Path(resource) = assign.right.as_ref() else {
        return Err(syn::Error::new_spanned(&assign.right, SHAPE));
    };
    if !is_resource_key {
        return Err(syn::Error::new_spanned(&assign.left, SHAPE));
    }
    Ok(Level::Authorize {
        action: action.value(),
        resource: resource.path.clone(),
    })
}

fn string_literal(expr: &Expr, message: &str) -> syn::Result<syn::LitStr> {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Str(lit), ..
        }) => Ok(lit.clone()),
        other => Err(syn::Error::new_spanned(other, message)),
    }
}

fn unknown_level(expr: &Expr) -> syn::Error {
    syn::Error::new_spanned(expr, format!("unknown submit level. Use {LEVELS}"))
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::derive_input;

    fn expand(tokens: proc_macro2::TokenStream) -> String {
        derive_input(tokens).to_string()
    }

    #[test]
    fn public_level() {
        let out = expand(quote! {
            #[input(submit = public)]
            struct SignUp { email: String }
        });
        assert!(out.contains("SubmitAuthority for SignUp"), "{out}");
        assert!(out.contains("SubmitLevel :: Public"), "{out}");
    }

    #[test]
    fn secured_levels() {
        let bare = expand(quote! { #[input(submit = secured)] struct A; });
        assert!(bare.contains("Secured { roles : & [] }"), "{bare}");
        let roles = expand(quote! { #[input(submit = secured("admin", "editor"))] struct A; });
        assert!(
            roles.contains(r#"Secured { roles : & ["admin" , "editor"] }"#),
            "{roles}"
        );
    }

    #[test]
    fn authorize_level_names_the_resource_and_checks_it_exists() {
        let out = expand(quote! {
            #[input(submit = authorize("update", resource = crate::models::Post))]
            struct EditPost;
        });
        assert!(out.contains(r#"action : "update""#), "{out}");
        assert!(out.contains(r#"resource : "Post""#), "{out}");
        assert!(
            out.contains("PhantomData :: < crate :: models :: Post >"),
            "{out}"
        );
    }

    #[test]
    fn unchecked_level_keeps_the_reason() {
        let out = expand(quote! {
            #[input(submit = unchecked, reason = "a layer checks the token")]
            struct Hook;
        });
        assert!(
            out.contains(r#"Unchecked { reason : "a layer checks the token" }"#),
            "{out}"
        );
    }

    #[test]
    fn generics_are_kept() {
        let out = expand(quote! {
            #[input(submit = public)]
            struct Wrapper<T: Clone> { inner: T }
        });
        assert!(out.contains("impl < T : Clone >"), "{out}");
        assert!(out.contains("for Wrapper < T >"), "{out}");
    }

    #[test]
    fn refusals_name_the_fix() {
        let cases = [
            (quote! { struct A; }, "needs `#[input(submit = …)]`"),
            (
                quote! { #[input(reason = "x")] struct A; },
                "needs `submit = …`",
            ),
            (
                quote! { #[input(submit = unchecked)] struct A; },
                "needs `reason",
            ),
            (
                quote! { #[input(submit = unchecked, reason = "  ")] struct A; },
                "must not be blank",
            ),
            (
                quote! { #[input(submit = public, reason = "x")] struct A; },
                "applies only to `submit = unchecked`",
            ),
            (
                quote! { #[input(submit = anyone)] struct A; },
                "unknown submit level",
            ),
            (
                quote! { #[input(submit = secured())] struct A; },
                "list a role",
            ),
            (
                quote! { #[input(submit = secured(admin))] struct A; },
                "string literal",
            ),
            (
                quote! { #[input(submit = secured(""))] struct A; },
                "must not be blank",
            ),
            (
                quote! { #[input(submit = authorize("update"))] struct A; },
                "authorize(\\\"action\\\"",
            ),
            (
                quote! { #[input(submit = authorize("update", model = Post))] struct A; },
                "authorize(\\\"action\\\"",
            ),
            (
                quote! { #[input(submit = public, extra = 1)] struct A; },
                "unknown key",
            ),
            (
                quote! { #[input(submit = public)] #[input(submit = public)] struct A; },
                "one `#[input(…)]`",
            ),
            (
                quote! { #[input(submit = public, submit = secured)] struct A; },
                "set twice",
            ),
            (
                quote! { #[input(public)] struct A; },
                "expected `submit = …`",
            ),
            (
                quote! { #[input(submit = unchecked, reason = "a", reason = "b")] struct A; },
                "`reason` is set twice",
            ),
            (
                quote! { #[input(submit = unchecked, reason = why)] struct A; },
                "`reason` must be a string literal",
            ),
            (
                quote! { #[input(submit = anyone("x"))] struct A; },
                "unknown submit level",
            ),
            (
                quote! { #[input(submit = (secured)("x"))] struct A; },
                "unknown submit level",
            ),
            (
                quote! { #[input(submit = 1)] struct A; },
                "unknown submit level",
            ),
            (
                quote! { #[input(submit = authorize(update, resource = Post))] struct A; },
                "authorize(\\\"action\\\"",
            ),
            (
                quote! { #[input(submit = authorize(" ", resource = Post))] struct A; },
                "the action must not be blank",
            ),
            (
                quote! { #[input(submit = authorize("update", Post))] struct A; },
                "authorize(\\\"action\\\"",
            ),
            (
                quote! { #[input(submit = authorize("update", resource = 1))] struct A; },
                "authorize(\\\"action\\\"",
            ),
        ];
        for (tokens, needle) in cases {
            let out = expand(tokens.clone());
            assert!(out.contains("compile_error"), "{tokens} -> {out}");
            assert!(out.contains(needle), "{tokens}: want {needle:?} in {out}");
        }
    }
}
