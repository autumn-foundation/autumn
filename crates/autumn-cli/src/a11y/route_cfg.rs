//! Route attribution: cfg decisions and route attributes.

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::collections::BTreeSet;

use super::calls::cfg_is_off;
use super::gates::{Gates, gated_end};
use super::markup_element::string_literal_value;
use super::routes::{ROUTE_ATTRS, RouteDecl};
use super::source::{is_cfg_test_attr, skip_cfg_test_item};

/// Whether a `cfg(…)` attribute body is on (`Some(true)`) or off
/// (`Some(false)`) for `features`. `None` when the scan cannot decide it.
pub(super) fn cfg_decision(
    attr: &proc_macro2::Group,
    features: Option<&BTreeSet<String>>,
) -> Option<bool> {
    if cfg_is_off(attr, features) {
        return Some(false);
    }
    let trees: Vec<TokenTree> = attr.stream().into_iter().collect();
    let [TokenTree::Ident(name), TokenTree::Group(args)] = trees.as_slice() else {
        return None;
    };
    if name != "cfg" {
        return None;
    }
    // `cfg(p)` is on when `cfg(not(p))` is off.
    let predicate = args.stream();
    let negated = proc_macro2::Group::new(Delimiter::Bracket, quote::quote!(cfg(not(#predicate))));
    cfg_is_off(&negated, features).then_some(true)
}

/// The blocks of a `cfg_if! { if #[cfg(…)] { … } else if … else { … } }` at
/// `trees[i]`, each with whether it is off for `features`.
///
/// A block is off when its `cfg` is off, or when a block before it is on. A
/// `cfg` that the scan cannot decide turns off no later block. `None` when
/// `trees[i]` does not start a `cfg_if!` of this shape.
pub(super) fn cfg_if_at(
    trees: &[TokenTree],
    i: usize,
    features: Option<&BTreeSet<String>>,
) -> Option<Vec<(proc_macro2::Group, bool)>> {
    if !matches!(&trees[i], TokenTree::Ident(id) if *id == "cfg_if")
        || !matches!(trees.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!')
    {
        return None;
    }
    let TokenTree::Group(body) = trees.get(i + 2)? else {
        return None;
    };
    let body: Vec<TokenTree> = body.stream().into_iter().collect();
    let ident =
        |at: usize, name: &str| matches!(body.get(at), Some(TokenTree::Ident(id)) if id == name);
    let group = |at: usize, delimiter: Delimiter| match body.get(at) {
        Some(TokenTree::Group(g)) if g.delimiter() == delimiter => Some(g.clone()),
        _ => None,
    };
    let mut out = Vec::new();
    let mut taken = false;
    let mut at = 0;
    loop {
        if ident(at, "if")
            && matches!(body.get(at + 1), Some(TokenTree::Punct(p)) if p.as_char() == '#')
            && let Some(attr) = group(at + 2, Delimiter::Bracket)
            && let Some(block) = group(at + 3, Delimiter::Brace)
        {
            let decision = cfg_decision(&attr, features);
            out.push((block, taken || decision == Some(false)));
            taken |= decision == Some(true);
            at += 4;
        } else if !out.is_empty()
            && let Some(block) = group(at, Delimiter::Brace)
        {
            // The final `else`.
            out.push((block, taken));
            at += 1;
            return (at == body.len()).then_some(out);
        } else {
            return None;
        }
        if at == body.len() {
            return Some(out);
        }
        if !ident(at, "else") {
            return None;
        }
        at += 1;
    }
}

/// Whether the inner attributes (`#![…]`) at the start of `trees` hold a
/// `cfg` or `cfg_attr` that is off for `features`.
pub(super) fn inner_cfg_is_off(trees: &[TokenTree], features: Option<&BTreeSet<String>>) -> bool {
    let mut i = 0;
    while let (
        Some(TokenTree::Punct(pound)),
        Some(TokenTree::Punct(bang)),
        Some(TokenTree::Group(attr)),
    ) = (trees.get(i), trees.get(i + 1), trees.get(i + 2))
    {
        if pound.as_char() != '#' || bang.as_char() != '!' || attr.delimiter() != Delimiter::Bracket
        {
            return false;
        }
        if cfg_is_off(attr, features) {
            return true;
        }
        i += 3;
    }
    false
}

/// The index past an item at `trees[i]` that [`collect_fns_in`] does not
/// index, or `None` when the item is indexed.
///
/// - A `#[cfg(test)]` item: test scaffolding is neither a route nor a
///   rendering path.
/// - An item under a `cfg` that is off for `features`: it is not in the build.
/// - A `macro_rules!` body: it holds templates, not definitions. Indexing the
///   `fn` inside one would make a real helper of the same name look defined
///   twice, and every call edge to it would be dropped.
///
/// [`collect_fns_in`]: super::routes::collect_fns_in
pub(super) fn skip_unindexed_item(
    trees: &[TokenTree],
    i: usize,
    features: Option<&BTreeSet<String>>,
    gates: &Gates,
) -> Option<usize> {
    // A gated item can be a match arm or a field inside a body, so it ends
    // where `skip_gated` says, not at the next brace group.
    if matches!(
        (trees.get(i), trees.get(i + 1)),
        (Some(TokenTree::Punct(p)), Some(TokenTree::Group(attr)))
            if p.as_char() == '#'
                && attr.delimiter() == Delimiter::Bracket
                && !is_cfg_test_attr(trees, i)
                && cfg_is_off(attr, features)
    ) {
        return Some(gated_end(trees, i, gates));
    }
    let off = is_cfg_test_attr(trees, i)
        || (matches!(&trees[i], TokenTree::Ident(ident) if *ident == "macro_rules")
            && matches!(trees.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!'));
    off.then(|| skip_cfg_test_item(trees, i + 2))
}

/// Read the attribute starting at `trees[i]` (a `#` followed by a bracket
/// group), returning any route it declares and the index just past it.
pub(super) fn read_attr(trees: &[TokenTree], i: usize) -> Option<(Option<RouteDecl>, usize)> {
    let TokenTree::Punct(p) = trees.get(i)? else {
        return None;
    };
    if p.as_char() != '#' {
        return None;
    }
    let TokenTree::Group(group) = trees.get(i + 1)? else {
        return None;
    };
    if group.delimiter() != Delimiter::Bracket {
        return None;
    }
    Some((route_from_attr(&group.stream()), i + 2))
}

/// Parse a route attribute body (`get("/settings", …)`, or a path-qualified
/// `autumn_web::get("/settings")`) into a [`RouteDecl`].
pub(super) fn route_from_attr(stream: &TokenStream) -> Option<RouteDecl> {
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    // The macro name is the last ident before the argument group.
    let group_at = trees.iter().position(
        |t| matches!(t, TokenTree::Group(g) if g.delimiter() == Delimiter::Parenthesis),
    )?;
    let TokenTree::Ident(name) = trees.get(group_at.checked_sub(1)?)? else {
        return None;
    };
    let name = name.to_string();
    let method = ROUTE_ATTRS
        .iter()
        .find(|(attr, _)| *attr == name)
        .map(|(_, method)| *method)?;
    let TokenTree::Group(args) = &trees[group_at] else {
        return None;
    };
    // The path is the first POSITIONAL string literal: `#[get(crate = "…",
    // "/a")]` is accepted by the route macros, so a literal that follows `=` is
    // a named argument's value, not the path.
    let arg_trees: Vec<TokenTree> = args.stream().into_iter().collect();
    let path = arg_trees.iter().enumerate().find_map(|(at, tree)| {
        let TokenTree::Literal(lit) = tree else {
            return None;
        };
        let named = matches!(
            at.checked_sub(1).and_then(|prev| arg_trees.get(prev)),
            Some(TokenTree::Punct(p)) if p.as_char() == '='
        );
        if named {
            None
        } else {
            string_literal_value(lit)
        }
    })?;
    Some(RouteDecl { method, path })
}

/// Index of the brace group holding a function body, searching from `start`
/// (just past the function name). Returns `None` for a body-less declaration
/// (a trait method signature), whose `;` is reached first.
pub(super) fn find_fn_body(trees: &[TokenTree], start: usize) -> Option<usize> {
    for (offset, tree) in trees.iter().enumerate().skip(start) {
        match tree {
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => return Some(offset),
            TokenTree::Punct(p) if p.as_char() == ';' => return None,
            _ => {}
        }
    }
    None
}
