//! The route macro half of the submit check.
//!
//! For each parameter, the route macro asks
//! `autumn_web::input::__private::Probe` for the level of its type. The
//! compiler resolves aliases and renamed imports, so a hidden `Valid<I>`
//! is checked too. The macro emits a const assertion that the route guard
//! meets each level, and an `InputDoc` list for the route listing.

use std::collections::HashSet;

use proc_macro2::{TokenStream, TokenTree};
use quote::{quote, quote_spanned};
use syn::spanned::Spanned as _;
use syn::{FnArg, GenericArgument, GenericParam, PathArguments, Type};

/// What the route macro emits for the inputs of one handler.
pub struct SubmitCheck {
    /// A module-level `const _` that holds one assertion per parameter.
    pub assertions: TokenStream,
    /// The `ApiDoc::inputs` expression.
    pub inputs: TokenStream,
}

/// The guard of the route, as written on the handler.
pub struct Guard {
    /// The `#[secured]` roles, or `None` without `#[secured]`.
    pub secured_roles: Option<Vec<String>>,
    /// The `#[authorize]` `(action, resource)` pairs.
    pub authorize: Vec<(String, String)>,
    /// The handler is `#[public]`.
    pub public: bool,
}

impl Guard {
    fn tokens(&self) -> TokenStream {
        let secured = self.secured_roles.is_some();
        let roles = self.secured_roles.as_deref().unwrap_or_default();
        let actions = self.authorize.iter().map(|(a, _)| a);
        let resources = self.authorize.iter().map(|(_, r)| r);
        quote! {
            ::autumn_web::input::RouteGuard {
                secured: #secured,
                roles: &[#(#roles),*],
                authorize: &[#((#actions, #resources)),*],
            }
        }
    }

    /// The guard in attribute syntax, for the diagnostic.
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        match self.secured_roles.as_deref() {
            Some([]) => parts.push("`#[secured]`".to_owned()),
            Some(roles) => {
                let list: Vec<String> = roles.iter().map(|r| format!("{r:?}")).collect();
                parts.push(format!("`#[secured({})]`", list.join(", ")));
            }
            None => {}
        }
        for (action, resource) in &self.authorize {
            parts.push(format!("`#[authorize({action:?}, resource = {resource})]`"));
        }
        if parts.is_empty() {
            return if self.public {
                "`#[public]`".to_owned()
            } else {
                "no guard".to_owned()
            };
        }
        parts.join(" and ")
    }
}

/// Build the assertions and input docs for `input_fn`.
///
/// A module-level const cannot name the handler's type parameters or
/// lifetimes. A parameter type that uses one is not checked. `Valid<T>`
/// still needs `T: SubmitAuthority` there.
pub fn emit(input_fn: &syn::ItemFn, guard: &Guard, native_cfg: &TokenStream) -> SubmitCheck {
    let generic_names: HashSet<String> = input_fn
        .sig
        .generics
        .params
        .iter()
        .filter_map(|param| match param {
            GenericParam::Type(t) => Some(t.ident.to_string()),
            GenericParam::Const(c) => Some(c.ident.to_string()),
            GenericParam::Lifetime(_) => None,
        })
        .collect();
    let params: Vec<&Type> = input_fn
        .sig
        .inputs
        .iter()
        .filter_map(|arg| match arg {
            FnArg::Typed(pat) => Some(&*pat.ty),
            FnArg::Receiver(_) => None,
        })
        .filter(|ty| nameable_at_module_level(ty, &generic_names))
        .collect();
    if params.is_empty() {
        return SubmitCheck {
            assertions: quote! {},
            inputs: quote! { &[] },
        };
    }

    let fn_name = &input_fn.sig.ident;
    let guard_tokens = guard.tokens();
    let guard_text = guard.describe();
    let mut checks = TokenStream::new();
    let mut declared = TokenStream::new();
    let mut docs = Vec::new();
    for ty in params {
        let name = type_display(display_type(ty));
        let level = quote_spanned! { ty.span()=>
            <::autumn_web::input::__private::Probe<#ty>>::SUBMIT
        };
        let message = format!(
            "input `{name}` of route `{fn_name}` needs a stronger guard than {guard_text}. \
             Make the route guard meet the `#[input(submit = …)]` level of `{name}`, \
             or change the level"
        )
        .replace('{', "{{")
        .replace('}', "}}");
        checks.extend(quote_spanned! { ty.span()=>
            if let ::core::option::Option::Some(level) = #level {
                ::core::assert!(#guard_tokens.satisfies(&level), #message);
            }
        });
        declared.extend(quote_spanned! { ty.span()=>
            <::autumn_web::input::__private::Probe<#ty>>::declared();
        });
        docs.push(quote! { ::autumn_web::input::__private::doc(#name, #level) });
    }
    SubmitCheck {
        assertions: quote! {
            #native_cfg
            const _: () = {
                #[allow(unused_imports)]
                use ::autumn_web::input::__private::NotAnInput as _;
                #checks
                // Never called. It names the type that lacks a declaration.
                #[allow(dead_code)]
                fn __autumn_declared() {
                    #declared
                }
            };
        },
        inputs: quote! {
            {
                #[allow(unused_imports)]
                use ::autumn_web::input::__private::NotAnInput as _;
                const __AUTUMN_ALL: &[::core::option::Option<::autumn_web::input::InputDoc>] =
                    &[#(#docs),*];
                const __AUTUMN_N: usize = ::autumn_web::input::__private::count(__AUTUMN_ALL);
                const __AUTUMN_INPUTS: [::autumn_web::input::InputDoc; __AUTUMN_N] =
                    ::autumn_web::input::__private::compact::<__AUTUMN_N>(__AUTUMN_ALL);
                const __AUTUMN_SLICE: &[::autumn_web::input::InputDoc] = &__AUTUMN_INPUTS;
                __AUTUMN_SLICE
            }
        },
    }
}

/// Whether a module-level const can name `ty`: no handler type parameter,
/// no lifetime, no `impl Trait` and no `Self`.
fn nameable_at_module_level(ty: &Type, generic_names: &HashSet<String>) -> bool {
    fn walk(tokens: TokenStream, generic_names: &HashSet<String>) -> bool {
        tokens.into_iter().all(|tt| match tt {
            TokenTree::Ident(ident) => {
                let name = ident.to_string();
                name != "impl" && name != "Self" && !generic_names.contains(&name)
            }
            TokenTree::Punct(punct) => punct.as_char() != '\'',
            TokenTree::Group(group) => walk(group.stream(), generic_names),
            TokenTree::Literal(_) => true,
        })
    }
    walk(quote!(#ty), generic_names)
}

/// The type to name in messages and the route listing: the payload of a
/// `Valid<Json<T>>`, also inside an `Option` or a `Result`.
fn display_type(ty: &Type) -> &Type {
    let unwrapped = single_generic(ty, "Option")
        .or_else(|| first_generic(ty, "Result"))
        .unwrap_or(ty);
    valid_inner(unwrapped).map_or(unwrapped, payload_type)
}

/// `I` from a `Valid<I>` parameter type.
fn valid_inner(ty: &Type) -> Option<&Type> {
    single_generic(ty, "Valid")
}

/// `T` from `Json<T>`, `Form<T>` or `Query<T>`, else the type itself.
fn payload_type(ty: &Type) -> &Type {
    ["Json", "Form", "Query"]
        .iter()
        .find_map(|wrapper| single_generic(ty, wrapper))
        .unwrap_or(ty)
}

fn single_generic<'a>(ty: &'a Type, name: &str) -> Option<&'a Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let last = path.path.segments.last()?;
    if last.ident != name {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    let mut types = args.args.iter().filter_map(|arg| match arg {
        GenericArgument::Type(ty) => Some(ty),
        _ => None,
    });
    match (types.next(), types.next()) {
        (Some(ty), None) => Some(ty),
        _ => None,
    }
}

fn first_generic<'a>(ty: &'a Type, name: &str) -> Option<&'a Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let last = path.path.segments.last()?;
    if last.ident != name {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    args.args.iter().find_map(|arg| match arg {
        GenericArgument::Type(ty) => Some(ty),
        _ => None,
    })
}

/// The type as source text, with spaces only between words and after commas.
fn type_display(ty: &Type) -> String {
    let raw = quote!(#ty).to_string();
    let mut out = String::new();
    for token in raw.split_whitespace() {
        let prev_word = out
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ',');
        let next_word = token
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '\'');
        if prev_word && (next_word || out.ends_with(',')) {
            out.push(' ');
        }
        out.push_str(token);
    }
    out
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::{Guard, emit, type_display};

    fn guard(secured_roles: Option<Vec<&str>>, public: bool) -> Guard {
        Guard {
            secured_roles: secured_roles.map(|r| r.into_iter().map(str::to_owned).collect()),
            authorize: Vec::new(),
            public,
        }
    }

    #[test]
    fn no_parameter_emits_nothing() {
        let f: syn::ItemFn = syn::parse_quote! { async fn h() {} };
        let out = emit(&f, &guard(None, true), &quote! {});
        assert!(out.assertions.is_empty());
        assert_eq!(out.inputs.to_string(), "& []");
    }

    #[test]
    fn a_valid_param_gets_an_assertion_and_a_doc() {
        let f: syn::ItemFn =
            syn::parse_quote! { async fn h(Valid(Json(x)): Valid<Json<models::NewPost>>) {} };
        let out = emit(&f, &guard(Some(vec!["admin"]), false), &quote! {});
        let assertions = out.assertions.to_string();
        assert!(assertions.contains("secured : true"), "{assertions}");
        assert!(
            assertions.contains(r#"roles : & ["admin"]"#),
            "{assertions}"
        );
        assert!(
            assertions.contains("Probe < Valid < Json < models :: NewPost > > >"),
            "{assertions}"
        );
        assert!(
            assertions.contains("input `models::NewPost` of route `h`"),
            "{assertions}"
        );
        assert!(
            assertions.contains(r#"than `#[secured(\"admin\")]`"#),
            "{assertions}"
        );
        let inputs = out.inputs.to_string();
        assert!(inputs.contains(r#"doc ("models::NewPost""#), "{inputs}");
    }

    #[test]
    fn every_parameter_is_probed_so_an_alias_is_checked() {
        let f: syn::ItemFn = syn::parse_quote! {
            async fn h(db: Db, body: AdminForm, q: Option<Valid<Query<A>>>) {}
        };
        let out = emit(&f, &guard(None, true), &quote! {});
        let assertions = out.assertions.to_string();
        assert_eq!(assertions.matches("const _").count(), 1, "{assertions}");
        assert_eq!(assertions.matches("assert !").count(), 3, "{assertions}");
        assert!(assertions.contains("Probe < AdminForm >"), "{assertions}");
        assert!(
            assertions.contains("input `A` of route `h`"),
            "{assertions}"
        );
    }

    #[test]
    fn the_message_names_an_open_route() {
        let f: syn::ItemFn = syn::parse_quote! { async fn h(v: Valid<Form<A>>) {} };
        let public = emit(&f, &guard(None, true), &quote! {})
            .assertions
            .to_string();
        assert!(public.contains("than `#[public]`"), "{public}");
        let open = emit(&f, &guard(None, false), &quote! {})
            .assertions
            .to_string();
        assert!(open.contains("than no guard"), "{open}");
    }

    #[test]
    fn braces_in_the_message_are_escaped() {
        let f: syn::ItemFn = syn::parse_quote! { async fn h(v: Valid<Json<A>>) {} };
        let g = Guard {
            secured_roles: Some(vec!["team:{id}".to_owned()]),
            authorize: Vec::new(),
            public: false,
        };
        let out = emit(&f, &g, &quote! {}).assertions.to_string();
        assert!(out.contains("team:{{id}}"), "{out}");
    }

    #[test]
    fn authorize_pairs_reach_the_guard() {
        let f: syn::ItemFn = syn::parse_quote! { async fn h(v: Valid<Json<A>>) {} };
        let g = Guard {
            secured_roles: None,
            authorize: vec![("update".to_owned(), "Post".to_owned())],
            public: false,
        };
        let out = emit(&f, &g, &quote! {}).assertions.to_string();
        assert!(
            out.contains(r#"authorize : & [("update" , "Post")]"#),
            "{out}"
        );
        assert!(out.contains("secured : false"), "{out}");
    }

    #[test]
    fn a_generic_handler_checks_only_its_concrete_parameters() {
        let f: syn::ItemFn = syn::parse_quote! {
            async fn h<S: Clone, T>(s: State<S>, v: Valid<Json<T>>, a: Valid<Json<Admin>>) {}
        };
        let out = emit(&f, &guard(None, true), &quote! {})
            .assertions
            .to_string();
        assert_eq!(out.matches("assert !").count(), 1, "{out}");
        assert!(out.contains("input `Admin`"), "{out}");
    }

    #[test]
    fn lifetimes_impl_trait_and_self_are_skipped() {
        let f: syn::ItemFn = syn::parse_quote! {
            async fn h(a: Foo<'static>, b: impl Tr, c: Box<Self>) {}
        };
        let out = emit(&f, &guard(None, true), &quote! {});
        assert!(out.assertions.is_empty());
    }

    #[test]
    fn a_fallible_input_is_named_by_its_payload() {
        let f: syn::ItemFn = syn::parse_quote! {
            async fn h(b: Result<Valid<Json<A>>, Rejection>, r: &'static str, t: (u8, u8)) {}
        };
        let out = emit(&f, &guard(None, true), &quote! {});
        let assertions = out.assertions.to_string();
        assert!(
            assertions.contains("input `A` of route `h`"),
            "{assertions}"
        );
        assert!(
            out.inputs.to_string().contains(r#"doc ("(u8, u8)""#),
            "{}",
            out.inputs
        );
    }

    #[test]
    fn a_combined_guard_is_described_in_full() {
        let f: syn::ItemFn = syn::parse_quote! { async fn h(v: Valid<Json<A>>) {} };
        let g = Guard {
            secured_roles: Some(Vec::new()),
            authorize: vec![("update".to_owned(), "Post".to_owned())],
            public: false,
        };
        let out = emit(&f, &g, &quote! {}).assertions.to_string();
        assert!(
            out.contains(r#"than `#[secured]` and `#[authorize(\"update\", resource = Post)]`"#),
            "{out}"
        );
    }

    #[test]
    fn type_display_keeps_words_apart() {
        let ty: syn::Type = syn::parse_quote! { <T as Tr>::A };
        assert_eq!(type_display(&ty), "<T as Tr>::A");
        let ty: syn::Type = syn::parse_quote! { HashMap<String, Vec<u8>> };
        assert_eq!(type_display(&ty), "HashMap<String, Vec<u8>>");
        let ty: syn::Type = syn::parse_quote! { dyn Fn(u8) -> u8 };
        assert_eq!(type_display(&ty), "dyn Fn(u8)->u8");
    }
}
