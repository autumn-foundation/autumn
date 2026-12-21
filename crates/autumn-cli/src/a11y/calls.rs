//! Route attribution: calls and the paths they pass.

use proc_macro2::{Delimiter, TokenTree};
use std::collections::BTreeSet;

use super::bindings::{is_resolvable_call, qualifier_is_module};
use super::gates::{Gates, gated_end};
use super::route_cfg::{cfg_if_at, find_fn_body, inner_cfg_is_off};
use super::routes::{CALL_KEYWORDS, Span, group_span, span_of};

/// Collect the names of free functions called anywhere in `trees`.
///
/// A call is an identifier immediately followed by a parenthesized group, which
/// already excludes a macro (`html!(…)`, whose `!` sits between the two). Four
/// shapes that match that pattern are still not calls this scan can resolve,
/// and each is skipped rather than guessed at:
///
/// - `page.sidebar()` — a method on a receiver whose type is unknown.
/// - `Widget::new()` — an associated function on a type. Rust names types in
///   `UpperCamelCase` and modules in `snake_case`, so an upper-case qualifier
///   marks the call as type-qualified; `views::sidebar()` stays resolvable.
/// - `fn helper(…)` / `struct Row(…)` — a declaration, not a call.
/// - a nested `fn` item — its body belongs to that function, which is indexed
///   in its own right; folding its calls into the enclosing one would attribute
///   markup to a function that never calls it.
///
/// Attribute bodies are skipped for the same reason: `#[cfg(test)]` would
/// otherwise register a call to `cfg`. A statement, match arm or field under a
/// `cfg` that is false for `features` is skipped whole.
///
/// Two more shapes are calls (issue #2666):
///
/// - `sidebar::<Html>()` — a turbofish sits between the name and the group.
/// - `rows.map(render_row)` — a function passed by name. An argument that is
///   only a path is recorded like a call; [`collect_bindings`] removes a name
///   that the function binds itself.
///
/// [`collect_bindings`]: super::bindings::collect_bindings
pub(super) fn collect_calls(
    trees: &[TokenTree],
    features: Option<&BTreeSet<String>>,
    gates: &Gates,
    out: &mut BTreeSet<String>,
    excluded: &mut Vec<Span>,
) {
    let mut i = 0;
    while i < trees.len() {
        // Skip a nested `fn NAME … { … }` item whole, name included.
        if let TokenTree::Ident(ident) = &trees[i]
            && *ident == "fn"
            && matches!(trees.get(i + 1), Some(TokenTree::Ident(_)))
        {
            i = find_fn_body(trees, i + 2).map_or(trees.len(), |body| body + 1);
            continue;
        }
        if let Some(branches) = cfg_if_at(trees, i, features) {
            for (block, off) in branches {
                let inner: Vec<TokenTree> = block.stream().into_iter().collect();
                if off {
                    excluded.push(group_span(&block));
                } else {
                    collect_calls(&inner, features, gates, out, excluded);
                }
            }
            i += 3;
            continue;
        }
        // Skip an attribute (`#` + bracket group) without descending into it.
        if let TokenTree::Punct(p) = &trees[i]
            && p.as_char() == '#'
            && let Some(TokenTree::Group(attr)) = trees.get(i + 1)
            && attr.delimiter() == Delimiter::Bracket
        {
            i = if cfg_is_off(attr, features) {
                let end = gated_end(trees, i, gates);
                excluded.push(span_of(trees, i, end));
                end
            } else {
                i + 2
            };
            continue;
        }
        if let TokenTree::Ident(ident) = &trees[i] {
            let name = ident.to_string();
            let args_at = turbofish_end(trees, i + 1).map_or(i + 1, |end| end + 1);
            if is_paren(trees.get(args_at))
                && is_resolvable_call(trees, i)
                && !CALL_KEYWORDS.contains(&name.as_str())
            {
                out.insert(call_key(trees, i, &name));
            }
            // The arguments of a call or a method call: a function can be
            // passed by name. A macro (`format!(…)`) has a `!` here instead.
            if let Some(TokenTree::Group(args)) = trees.get(args_at)
                && args.delimiter() == Delimiter::Parenthesis
                && !NOT_CALL_HEADS.contains(&name.as_str())
            {
                collect_paths_passed(args, out);
            }
            if args_at > i + 1 {
                // Past the turbofish: its type arguments hold no calls.
                i = args_at;
                continue;
            }
        }
        if let TokenTree::Group(group) = &trees[i] {
            let inner: Vec<TokenTree> = group.stream().into_iter().collect();
            // A block with a `#![cfg(…)]` that is off holds no calls.
            if !inner_cfg_is_off(&inner, features) {
                collect_calls(&inner, features, gates, out, excluded);
            }
        }
        i += 1;
    }
}

/// The key of a call to `name` at `trees[i]`: the bare name, or `::name` for
/// a path (`views::sidebar`). A path names a free item, so neither a local
/// helper nor a local binding of the same name can shadow it.
pub(super) fn call_key(trees: &[TokenTree], i: usize, name: &str) -> String {
    let path = i
        .checked_sub(1)
        .is_some_and(|prev| matches!(&trees[prev], TokenTree::Punct(p) if p.as_char() == ':'));
    if path {
        format!("::{name}")
    } else {
        name.to_owned()
    }
}

/// Keywords that can precede a parenthesized group that is not an argument
/// list: a condition, a pattern, a returned tuple.
pub(super) const NOT_CALL_HEADS: [&str; 9] = [
    "if", "while", "match", "return", "for", "in", "let", "fn", "struct",
];

/// Whether `tree` is a parenthesized group.
pub(super) fn is_paren(tree: Option<&TokenTree>) -> bool {
    matches!(tree, Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis)
}

/// The index of the `>` that closes a turbofish `::<…>` starting at
/// `trees[start]`, or `None` when no turbofish starts there.
pub(super) fn turbofish_end(trees: &[TokenTree], start: usize) -> Option<usize> {
    let punct =
        |at: usize, c: char| matches!(trees.get(at), Some(TokenTree::Punct(p)) if p.as_char() == c);
    if !(punct(start, ':') && punct(start + 1, ':') && punct(start + 2, '<')) {
        return None;
    }
    let mut depth = 0usize;
    for (at, tree) in trees.iter().enumerate().skip(start + 2) {
        let TokenTree::Punct(p) = tree else {
            continue;
        };
        match p.as_char() {
            '<' => depth += 1,
            // The `>` of a `->` in `Fn() -> T` closes nothing.
            '>' if !matches!(trees.get(at - 1), Some(TokenTree::Punct(q))
                    if q.as_char() == '-' && q.spacing() == proc_macro2::Spacing::Joint) =>
            {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// Record each argument in `args` that is only a path to a free function:
/// `render_row`, or `views::render_row`. A type-qualified path
/// (`Widget::render`) is skipped, as for a call.
pub(super) fn collect_paths_passed(args: &proc_macro2::Group, out: &mut BTreeSet<String>) {
    let trees: Vec<TokenTree> = args.stream().into_iter().collect();
    for arg in trees.split(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ',')) {
        // A path alternates an ident and a `::` (two `:` puncts).
        let is_path = !arg.is_empty()
            && arg.len() % 3 == 1
            && arg.iter().enumerate().all(|(at, tree)| match at % 3 {
                0 => matches!(tree, TokenTree::Ident(_)),
                _ => matches!(tree, TokenTree::Punct(p) if p.as_char() == ':'),
            });
        if !is_path {
            continue;
        }
        let last = arg.len() - 1;
        if last == 0 || qualifier_is_module(arg, last) {
            out.insert(call_key(arg, last, &arg[last].to_string()));
        }
    }
}

/// Whether the attribute body `attr` (`cfg(…)` or `cfg_attr(…)`) turns its
/// item off for `features`. The scan keeps the item when it cannot decide the
/// predicate, or has no known features.
///
/// A `cfg_attr` turns the item off when its condition holds and it injects a
/// false `cfg`, as [`crate::edge_scan::meta_cfg_excludes`] reads it.
pub(super) fn cfg_is_off(attr: &proc_macro2::Group, features: Option<&BTreeSet<String>>) -> bool {
    let Some(features) = features else {
        return false;
    };
    // Most attributes are neither (a doc comment, a derive): skip the parse.
    matches!(attr.stream().into_iter().next(), Some(TokenTree::Ident(id)) if id == "cfg" || id == "cfg_attr")
        && syn::parse2::<syn::Meta>(attr.stream())
            .is_ok_and(|meta| crate::edge_scan::meta_cfg_excludes(&meta, features))
}
