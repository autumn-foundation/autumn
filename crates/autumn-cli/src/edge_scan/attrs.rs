//! Read route attributes, `#[edge]` arguments and `#[cfg]` predicates.

use std::collections::BTreeSet;

use proc_macro2::TokenTree;

use super::{
    EDGE_CAPABILITIES, EDGE_GUARD_ATTRS, EDGE_REFUSED_ATTRS, EDGE_WRITE_METHOD_ATTRS, EdgeFn,
    EdgeUnsupported, ORIGIN_ONLY_EXTRACTORS, ROUTE_ATTRS,
};

/// The last `::` segment of an attribute path, e.g. `edge` for
/// `#[autumn_web::edge]`. Attribute paths with generic arguments are not
/// attribute macros, so a plain segment match is enough.
pub(super) fn attr_name(attr: &syn::Attribute) -> Option<String> {
    attr.path().segments.last().map(|s| s.ident.to_string())
}

/// Every attribute name visible on an item: each ordinary attribute's own
/// last path segment (what [`attr_name`] gives directly), plus — for each
/// `#[cfg_attr(condition, meta1, meta2, ...)]` whose condition does not
/// definitely resolve false — the last path segment of every meta in its
/// payload too.
///
/// `#[cfg_attr(feature = "edge-routes", edge)]` expands to exactly
/// `#[edge]` once `edge-routes` is on — real, valid Rust — but this scan's
/// marker search previously only ever looked at each attribute's own
/// top-level path, never `cfg_attr`'s payload, so a handler whose ONLY
/// `#[edge]` marker arrived this way was invisible to the scan entirely:
/// not merely excluded, but never even considered a candidate `EdgeFn` no
/// matter how the build was configured (Codex review on #2739, round 27,
/// P1). Conservative in the same direction as [`eval_cfg_meta`]: only a
/// condition that DEFINITELY resolves false drops the payload's names — an
/// unparseable condition (`target_os`, ...) still lets them through, since
/// wrongly hiding a real `#[edge]` marker is the dangerous direction here.
pub(super) fn attr_names_including_cfg_attr(
    attrs: &[syn::Attribute],
    default_features: &BTreeSet<String>,
) -> Vec<String> {
    let mut names = Vec::new();
    for attr in attrs {
        let Some(name) = attr_name(attr) else {
            continue;
        };
        if name == "cfg_attr"
            && let syn::Meta::List(list) = &attr.meta
        {
            names.extend(cfg_attr_active_marker_names(list, default_features));
        } else {
            names.push(name);
        }
    }
    names
}

/// Parses a `cfg_attr(condition, meta1, meta2, ...)` meta list's tokens into
/// the condition's resolution — `None` for "unresolvable", the same
/// convention [`eval_cfg_meta`] uses for a plain `#[cfg(...)]` — and its
/// meta list (empty if the part after the condition fails to parse as one).
/// `None` overall means the tokens aren't shaped like a `cfg_attr` payload
/// at all (no top-level `,`).
///
/// Takes the raw `MetaList` rather than a whole `syn::Attribute` so this
/// also works one level down, on a `cfg_attr(...)` meta NESTED inside
/// another `cfg_attr`'s own payload (`#[cfg_attr(feature = "a",
/// cfg_attr(feature = "b", edge))]` — real, valid Rust: rustc expands
/// `cfg_attr` recursively, verified directly via a real build).
///
/// Splits the raw tokens on the first top-level `,` by hand, rather than
/// parsing `condition` and the rest through one combined `syn::parse::Parse`
/// impl, specifically so an UNPARSEABLE condition still doesn't lose access
/// to the meta list after it: `?`-propagating a parse failure from a
/// combined parser would bail out before ever reaching the metas, defeating
/// every conservative "unresolvable stays visible" rule built on top of
/// this.
pub(super) fn cfg_attr_payload(
    list: &syn::MetaList,
    default_features: &BTreeSet<String>,
) -> Option<(Option<bool>, Vec<syn::Meta>)> {
    let tokens: Vec<TokenTree> = list.tokens.clone().into_iter().collect();
    let comma_index = tokens
        .iter()
        .position(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ','))?;
    let condition_tokens: proc_macro2::TokenStream =
        tokens[..comma_index].iter().cloned().collect();
    let condition = syn::parse2::<CfgPredicate>(condition_tokens)
        .ok()
        .map(|pred| pred.eval(default_features));
    let rest_tokens: proc_macro2::TokenStream = tokens[comma_index + 1..].iter().cloned().collect();
    let metas = syn::parse::Parser::parse2(
        syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
        rest_tokens,
    )
    .map(|metas| metas.into_iter().collect())
    .unwrap_or_default();
    Some((condition, metas))
}

/// The attribute names inside `#[cfg_attr(condition, meta1, meta2, ...)]`'s
/// payload, once `condition` is resolved against `default_features` —
/// empty when it definitely resolves false. Recurses into a NESTED
/// `cfg_attr(...)` meta the same way — `#[cfg_attr(feature = "a",
/// cfg_attr(feature = "b", edge))]` must surface `edge` once both
/// conditions hold, not the literal name `cfg_attr` (Codex review on
/// #2739, round 30, P1 — the direct, one-level `cfg_attr(cond, edge)` case
/// was round 27's fix; this is the same gap one level deeper, which rustc
/// itself expands just as readily).
pub(super) fn cfg_attr_active_marker_names(
    list: &syn::MetaList,
    default_features: &BTreeSet<String>,
) -> Vec<String> {
    let Some((condition, metas)) = cfg_attr_payload(list, default_features) else {
        return Vec::new();
    };
    if condition == Some(false) {
        return Vec::new();
    }
    let mut names = Vec::new();
    for meta in &metas {
        let Some(name) = meta.path().segments.last().map(|s| s.ident.to_string()) else {
            continue;
        };
        if name == "cfg_attr" {
            if let syn::Meta::List(inner) = meta {
                names.extend(cfg_attr_active_marker_names(inner, default_features));
            }
        } else {
            names.push(name);
        }
    }
    names
}

/// Whether an active `#[cfg_attr(condition, cfg(inner_condition), ...)]`
/// injects an exclusion this scan can PROVE — `condition` DEFINITELY
/// resolves true (so the injected attribute really is present) AND the
/// injected `cfg(...)`'s own predicate DEFINITELY resolves false. Verified
/// directly: a real build of `#[cfg_attr(feature = "outer", cfg(feature =
/// "inner"))] fn show() { ... }` with only `outer` enabled reports `show`
/// as "configured out," rustc's own diagnostic naming the injected
/// `cfg(...)` as the reason. Recurses into a nested `cfg_attr(...)` meta
/// the same way [`cfg_attr_active_marker_names`] does, for the identical
/// reason.
///
/// Every condition along the way must be DEFINITE, matching this scan's
/// standing conservative default everywhere else (only a PROVEN exclusion
/// ever excludes): an unresolvable outer condition, or an unresolvable
/// injected predicate, must not force an exclusion that might not be real —
/// the opposite direction from [`cfg_attr_active_marker_names`], which stays
/// conservative by keeping a marker VISIBLE on the same kind of
/// uncertainty, since here the dangerous mistake is excluding a route that
/// still compiles in, not crediting a phantom one (Codex review on #2739,
/// round 29, P2).
pub(super) fn cfg_attr_injects_a_false_cfg(
    list: &syn::MetaList,
    default_features: &BTreeSet<String>,
) -> bool {
    let Some((condition, metas)) = cfg_attr_payload(list, default_features) else {
        return false;
    };
    if condition != Some(true) {
        return false;
    }
    metas.iter().any(|meta| {
        let syn::Meta::List(inner) = meta else {
            return false;
        };
        if inner.path.is_ident("cfg") {
            return syn::parse2::<CfgPredicate>(inner.tokens.clone())
                .is_ok_and(|pred| !pred.eval(default_features));
        }
        inner.path.is_ident("cfg_attr") && cfg_attr_injects_a_false_cfg(inner, default_features)
    })
}

/// Build an [`EdgeFn`] when `attrs` contains an `#[edge]` marker and no
/// `#[cfg(...)]` on the same function definitely excludes it.
pub(super) fn edge_fn(
    attrs: &[syn::Attribute],
    sig: &syn::Signature,
    file: &str,
    crate_root: &str,
    module_path: &[String],
    default_features: &BTreeSet<String>,
) -> Option<EdgeFn> {
    let names = attr_names_including_cfg_attr(attrs, default_features);
    if !names.iter().any(|n| n == "edge") {
        return None;
    }
    // Several `#[cfg(...)]` are ANDed, as in Rust: one definitely false excludes the function,
    // as does a `cfg(...)` injected by an active `cfg_attr(...)`.
    let cfg_excludes = attrs
        .iter()
        .any(|attr| attr_cfg_excludes(attr, default_features));
    if cfg_excludes {
        return None;
    }
    let unsupported = unsupported_capabilities(attrs, &names, sig, default_features);
    let guards: Vec<String> = names
        .into_iter()
        .filter(|n| EDGE_GUARD_ATTRS.contains(&n.as_str()))
        .collect();
    Some(EdgeFn {
        name: sig.ident.to_string(),
        file: file.to_owned(),
        line: sig.ident.span().start().line,
        guards,
        unsupported,
        module_path: module_path.to_vec(),
        crate_root: crate_root.to_owned(),
    })
}

/// Every capability an `#[edge]` function needs that the edge cannot provide.
///
/// `names` are the function's attribute names, `cfg_attr` payloads included.
/// Each reason is one the macro or the `EdgeHandler` bound also gives, so a
/// valid app gets none.
pub(super) fn unsupported_capabilities(
    attrs: &[syn::Attribute],
    names: &[String],
    sig: &syn::Signature,
    default_features: &BTreeSet<String>,
) -> Vec<EdgeUnsupported> {
    let needs = edge_needs(attrs, default_features);
    let mut found: Vec<EdgeUnsupported> = needs
        .iter()
        .flatten()
        .filter(|need| !EDGE_CAPABILITIES.contains(&need.as_str()))
        .map(|need| EdgeUnsupported::Need(need.clone()))
        .collect();
    for name in names {
        if EDGE_WRITE_METHOD_ATTRS.contains(&name.as_str()) {
            found.push(EdgeUnsupported::Method(name.clone()));
        } else if EDGE_REFUSED_ATTRS.contains(&name.as_str()) {
            found.push(EdgeUnsupported::Refused(name.clone()));
        }
    }
    // Without a route macro there is no edge companion, and rustc accepts
    // any extractor.
    if !names.iter().any(|n| ROUTE_ATTRS.contains(&n.as_str())) {
        return found;
    }
    let mut extractors = Vec::new();
    for input in &sig.inputs {
        if let syn::FnArg::Typed(pat_type) = input {
            extractor_names(&pat_type.ty, &mut extractors);
        }
    }
    for (name, external) in extractors {
        if name == "EdgeIdentity" {
            // Unknown needs (`None`) add no reason: the macro reports those.
            if needs
                .as_ref()
                .is_some_and(|needs| !needs.iter().any(|need| need == "identity"))
            {
                found.push(EdgeUnsupported::UndeclaredIdentity);
            }
        } else if let Some((_, capability)) = ORIGIN_ONLY_EXTRACTORS
            .iter()
            .find(|(known, _)| *known == name)
        {
            found.push(EdgeUnsupported::Extractor {
                name,
                capability,
                external,
            });
        }
    }
    found
}

/// The capabilities every `#[edge(...)]` on the function declares, from
/// direct attributes and from active `cfg_attr` payloads. `None` when an
/// argument list does not parse: the macro reports that one, and the scan
/// cannot tell what it declares.
pub(super) fn edge_needs(
    attrs: &[syn::Attribute],
    default_features: &BTreeSet<String>,
) -> Option<Vec<String>> {
    let mut metas = Vec::new();
    for attr in attrs {
        match attr_name(attr).as_deref() {
            Some("edge") => metas.push(attr.meta.clone()),
            Some("cfg_attr") => {
                if let syn::Meta::List(list) = &attr.meta {
                    active_edge_metas(list, default_features, &mut metas);
                }
            }
            _ => {}
        }
    }
    let mut needs = Vec::new();
    for meta in &metas {
        match meta {
            syn::Meta::Path(_) => {}
            syn::Meta::List(list) => {
                needs
                    .extend(syn::parse::Parser::parse2(parse_edge_args, list.tokens.clone()).ok()?);
            }
            syn::Meta::NameValue(_) => return None,
        }
    }
    Some(needs)
}

/// The `edge` metas in an active `cfg_attr(condition, ...)` payload, nested
/// `cfg_attr` included.
pub(super) fn active_edge_metas(
    list: &syn::MetaList,
    default_features: &BTreeSet<String>,
    out: &mut Vec<syn::Meta>,
) {
    let Some((condition, metas)) = cfg_attr_payload(list, default_features) else {
        return;
    };
    if condition == Some(false) {
        return;
    }
    for meta in metas {
        match meta
            .path()
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .as_deref()
        {
            Some("edge") => out.push(meta),
            Some("cfg_attr") => {
                if let syn::Meta::List(inner) = &meta {
                    active_edge_metas(inner, default_features, out);
                }
            }
            _ => {}
        }
    }
}

/// The macro's `#[edge(...)]` grammar: `needs(a, b)` and `crate = "path"`, in
/// any order, with an optional trailing comma. Returns the `needs` names, with
/// any `r#` prefix removed.
pub(super) fn parse_edge_args(input: syn::parse::ParseStream) -> syn::Result<Vec<String>> {
    let mut needs = Vec::new();
    while !input.is_empty() {
        let key: syn::Ident = syn::ext::IdentExt::parse_any(input)?;
        if key == "crate" {
            input.parse::<syn::Token![=]>()?;
            input.parse::<syn::LitStr>()?;
        } else if key == "needs" {
            let content;
            syn::parenthesized!(content in input);
            let names =
                syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated(
                    &content,
                )?;
            needs.extend(names.iter().map(|name| {
                let name = name.to_string();
                name.strip_prefix("r#").unwrap_or(&name).to_owned()
            }));
        } else {
            return Err(syn::Error::new(key.span(), "unknown `#[edge]` option"));
        }
        if input.is_empty() {
            break;
        }
        input.parse::<syn::Token![,]>()?;
    }
    Ok(needs)
}

/// The type names a module defines itself: `type`, `struct`, `enum`, `union`,
/// and the new name of a `use ... as Name`.
pub(super) fn local_type_names(items: &[syn::Item]) -> BTreeSet<String> {
    fn renames(tree: &syn::UseTree, out: &mut BTreeSet<String>) {
        match tree {
            syn::UseTree::Rename(rename) => {
                out.insert(rename.rename.to_string());
            }
            syn::UseTree::Path(path) => renames(&path.tree, out),
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    renames(tree, out);
                }
            }
            syn::UseTree::Name(_) | syn::UseTree::Glob(_) => {}
        }
    }
    let mut names = BTreeSet::new();
    for item in items {
        match item {
            syn::Item::Type(item) => {
                names.insert(item.ident.to_string());
            }
            syn::Item::Struct(item) => {
                names.insert(item.ident.to_string());
            }
            syn::Item::Enum(item) => {
                names.insert(item.ident.to_string());
            }
            syn::Item::Union(item) => {
                names.insert(item.ident.to_string());
            }
            syn::Item::Use(item) => renames(&item.tree, &mut names),
            _ => {}
        }
    }
    names
}

/// The extractor type names in one parameter type, each with whether it is
/// written as a path: its last path segment, the
/// elements of a tuple, and the inner type of `Option`/`Result`.
pub(super) fn extractor_names(ty: &syn::Type, out: &mut Vec<(String, bool)>) {
    match ty {
        syn::Type::Path(path) => {
            let Some(last) = path.path.segments.last() else {
                return;
            };
            // Only a bare `Db` may name a local type. Any path, also
            // `crate::origin::Db`, can be a re-export of the framework's.
            let external = path.path.segments.len() > 1 || path.path.leading_colon.is_some();
            let name = last.ident.to_string();
            if name == "Option" || name == "Result" {
                if let syn::PathArguments::AngleBracketed(args) = &last.arguments
                    && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
                {
                    extractor_names(inner, out);
                }
            } else {
                out.push((name, external));
            }
        }
        syn::Type::Tuple(tuple) => {
            for elem in &tuple.elems {
                extractor_names(elem, out);
            }
        }
        syn::Type::Paren(inner) => extractor_names(&inner.elem, out),
        syn::Type::Group(inner) => extractor_names(&inner.elem, out),
        _ => {}
    }
}

/// A `#[cfg(...)]` predicate this scan can fully resolve: built only from
/// `feature = "x"` leaves and the stable `true`/`false` boolean-literal
/// predicates, combined with `not`, `all`, and `any`.
pub(super) enum CfgPredicate {
    Feature(String),
    Bool(bool),
    Not(Box<Self>),
    All(Vec<Self>),
    Any(Vec<Self>),
}

impl syn::parse::Parse for CfgPredicate {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        // `syn::Ident`'s own `Parse` rejects `true`/`false`; `parse_any` accepts them, which makes
        // the `true`/`false` branch below reachable.
        let ident: syn::Ident = syn::ext::IdentExt::parse_any(input)?;
        if ident == "feature" {
            input.parse::<syn::Token![=]>()?;
            let lit: syn::LitStr = input.parse()?;
            return Ok(Self::Feature(lit.value()));
        }
        // `true`/`false` are Rust's stable constant cfg predicates: `#[cfg(false)]` always excludes
        // the item. Treating them as unresolvable would fall back to "not excluded" and credit a
        // route the build compiles out.
        if ident == "true" || ident == "false" {
            return Ok(Self::Bool(ident == "true"));
        }
        if ident == "not" {
            let content;
            syn::parenthesized!(content in input);
            let inner: Self = content.parse()?;
            return Ok(Self::Not(Box::new(inner)));
        }
        if ident == "all" || ident == "any" {
            let content;
            syn::parenthesized!(content in input);
            let list =
                syn::punctuated::Punctuated::<Self, syn::Token![,]>::parse_terminated(&content)?;
            let parts: Vec<Self> = list.into_iter().collect();
            return Ok(if ident == "all" {
                Self::All(parts)
            } else {
                Self::Any(parts)
            });
        }
        // Anything else — `target_os`, `debug_assertions`, a name this scan
        // does not know — is not part of the resolvable grammar.
        Err(input.error("cfg predicate not resolvable by this scan"))
    }
}

impl CfgPredicate {
    /// Evaluate against the crate's default-on feature set. Only called after
    /// a full, successful parse, so every leaf is a plain feature name.
    pub(super) fn eval(&self, default_features: &BTreeSet<String>) -> bool {
        match self {
            Self::Feature(name) => default_features.contains(name),
            Self::Bool(value) => *value,
            Self::Not(inner) => !inner.eval(default_features),
            Self::All(parts) => parts.iter().all(|p| p.eval(default_features)),
            Self::Any(parts) => parts.iter().any(|p| p.eval(default_features)),
        }
    }
}

/// Try to fully resolve the body of one `#[cfg(...)]` attribute against
/// `default_features`.
///
/// `None` means "stay conservative": a non-`cfg` attribute, a predicate this
/// scan does not parse (`target_os`, ...), or one with trailing tokens it does
/// not understand. A caller treats `None` the same as `Some(true)`: only
/// `Some(false)` ever excludes an item.
pub fn eval_cfg_meta(meta: &syn::Meta, default_features: &BTreeSet<String>) -> Option<bool> {
    if !meta.path().is_ident("cfg") {
        return None;
    }
    let syn::Meta::List(list) = meta else {
        return None;
    };
    syn::parse2::<CfgPredicate>(list.tokens.clone())
        .ok()
        .map(|pred| pred.eval(default_features))
}

/// Whether `attr`, on its own, excludes whatever it's attached to: either a
/// literal `#[cfg(...)]` that [`eval_cfg_meta`] resolves as definitely
/// false, or an active `#[cfg_attr(condition, cfg(inner), ...)]` whose
/// injected `cfg(...)` [`cfg_attr_injects_a_false_cfg`] resolves as
/// definitely false the same way. Every AST-level cfg-exclusion check in
/// this module should go through this rather than `eval_cfg_meta` alone —
/// `mod`-level exclusion checks (inline-module discovery in [`scan_items`]
/// and out-of-line discovery in [`collect_out_of_line_mods`]) previously
/// only checked the literal form, so `#[cfg_attr(feature = "outer",
/// cfg(feature = "inner"))] mod
/// premium { ... }` with only `outer` on kept scanning a module real Rust
/// strips out entirely (verified directly via a real build: the module
/// name itself becomes unresolved) — both its `#[edge]` handlers and its
/// `edge_routes![]` registrations were credited as active (Codex review on
/// #2739, round 33, P2; [`edge_fn`]'s own version of this check, added in
/// round 29, was the only one already correct).
///
/// [`scan_items`]: super::sources::scan_items
/// [`collect_out_of_line_mods`]: super::sources::collect_out_of_line_mods
pub(super) fn attr_cfg_excludes(
    attr: &syn::Attribute,
    default_features: &BTreeSet<String>,
) -> bool {
    meta_cfg_excludes(&attr.meta, default_features)
}

/// [`attr_cfg_excludes`] on the body of an attribute (`cfg(…)` or
/// `cfg_attr(…)`). `autumn a11y verify` reads tokens, not a `syn` AST, so it
/// calls this directly.
pub fn meta_cfg_excludes(meta: &syn::Meta, default_features: &BTreeSet<String>) -> bool {
    if eval_cfg_meta(meta, default_features) == Some(false) {
        return true;
    }
    let syn::Meta::List(list) = meta else {
        return false;
    };
    meta.path().is_ident("cfg_attr") && cfg_attr_injects_a_false_cfg(list, default_features)
}
