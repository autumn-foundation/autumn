//! Type classification.

use proc_macro2::{TokenStream, TokenTree};
use syn::Type;

use super::env::Kind;
use super::helpers::{name_is_handle_part, names_handle_type};
use super::std_paths::std_prefix;
use super::surface::{
    CARRIER_TYPES, HANDLE_TYPES, LAZY_DB_WRAPPERS, SMART_POINTERS, STATE_EXTRACTORS,
};

/// Does this token stream name a tracked name (recursing into groups)?
pub(super) fn tokens_mention_any(tokens: &TokenStream, tracked: &impl Fn(&str) -> bool) -> bool {
    tokens.clone().into_iter().any(|tt| match tt {
        TokenTree::Ident(ident) => tracked(&ident.to_string()),
        TokenTree::Group(group) => tokens_mention_any(&group.stream(), tracked),
        _ => false,
    })
}

/// What a parameter or annotated binding of type `ty` holds.
pub(super) fn type_kind(ty: &Type) -> Kind {
    // A container first: `Vec<Db>` and `Vec<PgPostRepository>` agree.
    match type_depth(ty) {
        _ if type_is_lazy_db(ty) => Kind::LazyDb,
        0 if type_is_handle(ty) => Kind::Handle,
        0 => Kind::Plain,
        1 => Kind::Carrier,
        _ => Kind::Nested,
    }
}

/// How deep handles sit in a container type: 1 for `Vec<PgPostRepository>`,
/// 2 or more for `Vec<Vec<PgPostRepository>>`, 0 for no container of
/// handles. A smart pointer adds no depth.
pub(super) fn type_depth(ty: &Type) -> u8 {
    let part = |inner: &Type| {
        if type_is_handle_part(inner) {
            1
        } else {
            match type_depth(inner) {
                0 => 0,
                d => d.saturating_add(1),
            }
        }
    };
    match ty {
        Type::Reference(r) => type_depth(&r.elem),
        Type::Ptr(p) => type_depth(&p.elem),
        Type::Paren(p) => type_depth(&p.elem),
        Type::Group(g) => type_depth(&g.elem),
        Type::Array(a) => part(&a.elem),
        Type::Slice(s) => part(&s.elem),
        Type::Tuple(t) => t.elems.iter().map(part).max().unwrap_or(0),
        Type::Path(path) => path.path.segments.last().map_or(0, |segment| {
            let name = segment.ident.to_string();
            let mut args = generic_types(segment);
            if SMART_POINTERS.contains(&name.as_str()) {
                return args.next().map_or(0, type_depth);
            }
            if name == "Result" {
                let ok = args.next();
                let err = args.next().map_or(0, part);
                // A `Result` of a handle is a container of it, like an
                // `Option`.
                if ok.is_some_and(type_is_handle_part) {
                    return err.max(1);
                }
                return ok.map_or(0, part).max(err);
            }
            if CARRIER_TYPES.contains(&name.as_str()) {
                return args.map(part).max().unwrap_or(0);
            }
            0
        }),
        _ => 0,
    }
}

/// Standard and primitive type names that cannot hold a handle unless a
/// type argument does.
pub(super) const PLAIN_STD_TYPES: &[&str] = &[
    "bool",
    "char",
    "str",
    "String",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "f32",
    "f64",
    "Vec",
    "VecDeque",
    "Option",
    "Result",
    "HashMap",
    "HashSet",
    "BTreeMap",
    "BTreeSet",
    "BinaryHeap",
    "LinkedList",
    "Box",
    "Arc",
    "Rc",
];

/// Is `ty` made only of [`PLAIN_STD_TYPES`], with no `_` left to infer?
pub(super) fn type_is_plain_std(ty: &Type) -> bool {
    match ty {
        Type::Reference(r) => type_is_plain_std(&r.elem),
        Type::Ptr(p) => type_is_plain_std(&p.elem),
        Type::Paren(p) => type_is_plain_std(&p.elem),
        Type::Group(g) => type_is_plain_std(&g.elem),
        Type::Array(a) => type_is_plain_std(&a.elem),
        Type::Slice(s) => type_is_plain_std(&s.elem),
        Type::Tuple(t) => t.elems.iter().all(type_is_plain_std),
        // `custom::Vec<i64>` may hold anything.
        Type::Path(path) if path.qself.is_none() && std_prefix(&path.path) => {
            path.path.segments.last().is_some_and(|segment| {
                PLAIN_STD_TYPES.contains(&segment.ident.to_string().as_str())
                    && match &segment.arguments {
                        syn::PathArguments::None => true,
                        syn::PathArguments::AngleBracketed(args) => {
                            args.args.iter().all(|arg| match arg {
                                syn::GenericArgument::Type(inner) => type_is_plain_std(inner),
                                syn::GenericArgument::Lifetime(_) => true,
                                _ => false,
                            })
                        }
                        syn::PathArguments::Parenthesized(_) => false,
                    }
            })
        }
        _ => false,
    }
}

/// The type arguments of a path segment: `T` in `Vec<T>`.
pub(super) fn generic_types(segment: &syn::PathSegment) -> impl Iterator<Item = &Type> {
    let args = match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => Some(args.args.iter()),
        _ => None,
    };
    args.into_iter().flatten().filter_map(|arg| match arg {
        syn::GenericArgument::Type(inner) => Some(inner),
        _ => None,
    })
}

/// Does this type name a database handle — directly, behind a reference, or
/// inside an extractor wrapper such as `Extension<Db>`?
pub(super) fn type_is_handle(ty: &Type) -> bool {
    match ty {
        Type::Reference(r) => type_is_handle(&r.elem),
        Type::Ptr(p) => type_is_handle(&p.elem),
        Type::Paren(p) => type_is_handle(&p.elem),
        Type::Group(g) => type_is_handle(&g.elem),
        Type::Path(path) => {
            let Some(segment) = path.path.segments.last() else {
                return false;
            };
            let name = segment.ident.to_string();
            if HANDLE_TYPES.contains(&name.as_str())
                || name.ends_with("Db")
                || name.ends_with("Repository")
            {
                return true;
            }
            // A shared-state extractor holds what the router was given:
            // `State<PgPostRepository>`, `Extension<Arc<dyn PostRepository>>`.
            if STATE_EXTRACTORS.contains(&name.as_str()) {
                return generic_types(segment).any(type_is_handle);
            }
            // A smart pointer derefs to what it holds: `Arc<PgPostRepository>`.
            // Any other wrapper (`Json<…>`, `Form<…>`) counts for an *exact*
            // handle type only, so `Form<NewRepository>` is not a handle.
            // A `Result` is a handle only through its `Ok` side.
            let smart_pointer = SMART_POINTERS.contains(&name.as_str());
            let take = if name == "Result" { 1 } else { usize::MAX };
            generic_types(segment).take(take).any(|inner| {
                type_is_exact_handle(inner) || (smart_pointer && type_is_handle_part(inner))
            })
        }
        // `dyn PostRepository`, `impl PostRepository`.
        Type::TraitObject(t) => bounds_name_handle(&t.bounds),
        Type::ImplTrait(t) => bounds_name_handle(&t.bounds),
        _ => false,
    }
}

/// A handle type inside a container or a smart pointer: a
/// [`name_is_handle_part`] name, or a trait object of a handle type.
pub(super) fn type_is_handle_part(ty: &Type) -> bool {
    match ty {
        Type::Reference(r) => type_is_handle_part(&r.elem),
        Type::Ptr(p) => type_is_handle_part(&p.elem),
        Type::Paren(p) => type_is_handle_part(&p.elem),
        Type::Group(g) => type_is_handle_part(&g.elem),
        Type::Path(path) => path.path.segments.last().is_some_and(|segment| {
            let name = segment.ident.to_string();
            name_is_handle_part(&name)
                || (SMART_POINTERS.contains(&name.as_str())
                    && generic_types(segment).any(type_is_handle_part))
        }),
        Type::TraitObject(t) => bounds_name_handle(&t.bounds),
        Type::ImplTrait(t) => bounds_name_handle(&t.bounds),
        _ => false,
    }
}

/// Does one of these trait bounds name a handle type?
pub(super) fn bounds_name_handle<P>(
    bounds: &syn::punctuated::Punctuated<syn::TypeParamBound, P>,
) -> bool {
    bounds.iter().any(|bound| match bound {
        syn::TypeParamBound::Trait(t) => names_handle_type(&t.path),
        _ => false,
    })
}

/// A type named exactly like a framework handle, ignoring the name-suffix
/// heuristic. Used when peering inside extractor generics, where a suffix match
/// would sweep in unrelated application types.
pub(super) fn type_is_exact_handle(ty: &Type) -> bool {
    match ty {
        Type::Reference(r) => type_is_exact_handle(&r.elem),
        Type::Ptr(p) => type_is_exact_handle(&p.elem),
        Type::Paren(p) => type_is_exact_handle(&p.elem),
        Type::Group(g) => type_is_exact_handle(&g.elem),
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|s| HANDLE_TYPES.contains(&s.ident.to_string().as_str())),
        _ => false,
    }
}

/// Does this type name `LazyDb`, directly or inside a `LAZY_DB_WRAPPERS`
/// wrapper? No name-suffix rule: a `*Repository`'s own `checkout()` may be a
/// query (Codex review, PR #2762).
pub(super) fn type_is_lazy_db(ty: &Type) -> bool {
    match ty {
        Type::Reference(r) => type_is_lazy_db(&r.elem),
        Type::Ptr(p) => type_is_lazy_db(&p.elem),
        Type::Paren(p) => type_is_lazy_db(&p.elem),
        Type::Group(g) => type_is_lazy_db(&g.elem),
        Type::Path(path) => path.path.segments.last().is_some_and(|segment| {
            let take = if segment.ident == "Result" {
                1
            } else {
                usize::MAX
            };
            segment.ident == "LazyDb"
                || (LAZY_DB_WRAPPERS.contains(&segment.ident.to_string().as_str())
                    && generic_types(segment).take(take).any(type_is_lazy_db))
        }),
        _ => false,
    }
}
