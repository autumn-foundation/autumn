//! Route attribution: expressions, bindings and resolvable calls.

use proc_macro2::{Delimiter, TokenTree};
use std::collections::BTreeSet;

use super::routes::{BLOCK_KEYWORDS, CONDITION_KEYWORDS, DECL_KEYWORDS};

/// The index past a statement, a field or an arm body that starts at
/// `trees[start]`.
///
/// It ends after a `;` or `,`, or after a brace group that closes it. A `,`
/// does not end it inside generics (`has_generics`, or a turbofish `::<`) or
/// a closure argument list. A brace group that an expression goes on past
/// (`{ … } else`, `S { .. } = …`, `unsafe { … } + x`) does not end it either.
pub(super) fn skip_expr(trees: &[TokenTree], start: usize, has_generics: bool) -> usize {
    let punct = |at: usize| match trees.get(at) {
        Some(TokenTree::Punct(p)) => Some(p.as_char()),
        _ => None,
    };
    let mut i = start;
    let mut angles = 0usize;
    let mut in_closure_args = false;
    // Set from `if`/`while`/`match` to the body block.
    let mut in_condition = false;
    while let Some(tree) = trees.get(i) {
        let at = i;
        i += 1;
        match tree {
            TokenTree::Ident(id) if CONDITION_KEYWORDS.iter().any(|kw| id == kw) => {
                in_condition = true;
            }
            TokenTree::Punct(p) => match p.as_char() {
                ';' => break,
                ',' if angles == 0 && !in_closure_args => break,
                '<' if has_generics || (at >= 1 && punct(at - 1) == Some(':')) => angles += 1,
                '>' if angles > 0 && (at == 0 || punct(at - 1) != Some('-')) => angles -= 1,
                // A closure list opens where an expression starts; a `|` after
                // an operand is a bitwise or.
                '|' if angles == 0
                    && (in_closure_args
                        || at == start
                        || matches!(&trees[at - 1], TokenTree::Punct(_))
                        || matches!(&trees[at - 1], TokenTree::Ident(id) if id == "move")) =>
                {
                    in_closure_args = !in_closure_args;
                }
                _ => {}
            },
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => {
                if in_condition && at > start && is_condition_operand_lead(&trees[at - 1]) {
                    continue;
                }
                in_condition = false;
                let goes_on = match trees.get(i) {
                    Some(TokenTree::Punct(p)) => ![';', ',', '#'].contains(&p.as_char()),
                    Some(TokenTree::Ident(id)) => ["else", "in", "as"].iter().any(|kw| id == kw),
                    Some(TokenTree::Group(_) | TokenTree::Literal(_)) | None => false,
                };
                if !goes_on {
                    if matches!(punct(i), Some(';' | ',')) {
                        i += 1;
                    }
                    break;
                }
            }
            _ => {}
        }
    }
    i
}

/// Whether a block after `prev` is an operand of a condition, not its body:
/// `prev` is the keyword, a block keyword (`unsafe`), or an operator. A `>`,
/// `?` or `.` can end a type or an operand (`x as Vec<u8> {`), so those do not
/// count. `;` and `,` end the expression.
pub(super) fn is_condition_operand_lead(prev: &TokenTree) -> bool {
    match prev {
        TokenTree::Ident(id) => CONDITION_KEYWORDS
            .iter()
            .chain(&BLOCK_KEYWORDS)
            .any(|kw| id == kw),
        TokenTree::Punct(p) => !['>', '?', '.', ';', ','].contains(&p.as_char()),
        _ => false,
    }
}

/// Every identifier in `trees`, at any depth.
///
/// Used on a parameter list, where the binding names are mixed with type names.
/// Collecting both over-approximates what is shadowed, which only ever drops a
/// call edge — the safe direction — and type names are `UpperCamelCase` while
/// function names are `snake_case`, so they rarely collide in practice.
pub(super) fn collect_idents(trees: &[TokenTree], out: &mut BTreeSet<String>) {
    for tree in trees {
        match tree {
            TokenTree::Ident(ident) => {
                out.insert(ident.to_string());
            }
            TokenTree::Group(group) => {
                collect_idents(&group.stream().into_iter().collect::<Vec<_>>(), out);
            }
            _ => {}
        }
    }
}

/// Names bound anywhere in `trees`: by a `let`, a closure argument list, a
/// `for` loop, a match arm, or a `matches!` pattern.
///
/// All are read loosely — every identifier in the pattern, at any depth —
/// because over-collecting only drops a call edge, while under-collecting
/// would let a shadowed name resolve to an unrelated function.
pub(super) fn collect_bindings(trees: &[TokenTree], out: &mut BTreeSet<String>) {
    let is_punct =
        |at: usize, c: char| matches!(trees.get(at), Some(TokenTree::Punct(p)) if p.as_char() == c);
    let is_ident =
        |at: usize, name: &str| matches!(trees.get(at), Some(TokenTree::Ident(id)) if *id == name);
    // `=>` at `trees[at]`.
    let is_fat_arrow = |at: usize| {
        matches!(trees.get(at), Some(TokenTree::Punct(p)) if p.as_char() == '=' && p.spacing() == proc_macro2::Spacing::Joint)
            && is_punct(at + 1, '>')
    };
    // Where the current match-arm pattern starts.
    let mut arm_start = 0;
    let mut i = 0;
    while i < trees.len() {
        match &trees[i] {
            // `for PATTERN in …`. A `for` with no `in` before the next `;` or
            // block (`impl X for Y { … }`, `for<'a>`) binds nothing.
            TokenTree::Ident(ident) if *ident == "for" && !is_punct(i + 1, '<') => {
                let end = trees[i + 1..]
                    .iter()
                    .position(|t| match t {
                        TokenTree::Ident(id) => *id == "in",
                        TokenTree::Punct(p) => p.as_char() == ';',
                        TokenTree::Group(g) => g.delimiter() == Delimiter::Brace,
                        TokenTree::Literal(_) => false,
                    })
                    .map(|at| i + 1 + at);
                if let Some(end) = end.filter(|end| is_ident(*end, "in")) {
                    collect_idents(&trees[i + 1..end], out);
                    i = end;
                }
            }
            // `PATTERN =>` binds every name in the pattern. A guard
            // (`PATTERN if cond =>`) binds nothing, so it is left out.
            TokenTree::Punct(_) if is_fat_arrow(i) => {
                let guard = (arm_start..i).find(|at| is_ident(*at, "if")).unwrap_or(i);
                collect_idents(&trees[arm_start..guard], out);
                i += 1;
                arm_start = i + 1;
            }
            TokenTree::Punct(p) if p.as_char() == ',' || p.as_char() == ';' => {
                arm_start = i + 1;
            }
            // `matches!(value, PATTERN)`.
            TokenTree::Ident(ident) if *ident == "matches" && is_punct(i + 1, '!') => {
                if let Some(TokenTree::Group(args)) = trees.get(i + 2) {
                    let args: Vec<TokenTree> = args.stream().into_iter().collect();
                    if let Some(comma) = args
                        .iter()
                        .position(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ','))
                    {
                        collect_idents(&args[comma + 1..], out);
                    }
                }
            }
            TokenTree::Ident(ident) if *ident == "let" => {
                i += 1;
                while let Some(tree) = trees.get(i) {
                    match tree {
                        TokenTree::Punct(p) if p.as_char() == '=' || p.as_char() == ';' => break,
                        TokenTree::Ident(id) => {
                            out.insert(id.to_string());
                        }
                        TokenTree::Group(group) => {
                            collect_idents(&group.stream().into_iter().collect::<Vec<_>>(), out);
                        }
                        TokenTree::Punct(_) | TokenTree::Literal(_) => {}
                    }
                    i += 1;
                }
            }
            // A closure argument list, patterns included (`|(id, row)|`).
            TokenTree::Punct(p) if p.as_char() == '|' => {
                if let Some(end) = closure_args_end(trees, i, out) {
                    i = end;
                }
            }
            TokenTree::Group(group) => {
                collect_bindings(&group.stream().into_iter().collect::<Vec<_>>(), out);
                // A brace group ends an arm body, unless it is part of the
                // pattern (`V { row } =>`, `V { a } | W { b } =>`).
                let in_pattern = group.delimiter() != Delimiter::Brace
                    || is_fat_arrow(i + 1)
                    || is_punct(i + 1, '|')
                    || is_ident(i + 1, "if");
                if !in_pattern {
                    arm_start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// The index of the `|` that closes a closure argument list opened by the `|`
/// at `trees[open]`, after adding every name in it to `out`. `None`, and
/// nothing added, when `trees[open]` does not open one.
///
/// A list opens where an expression starts: at the start of a group, after a
/// punct (`=`, `,`, `=>`), or after `move`. A `|` after an operand is a
/// bitwise or or a pattern alternative (`A | B`). A list ends before a `;` or
/// a `=>`.
pub(super) fn closure_args_end(
    trees: &[TokenTree],
    open: usize,
    out: &mut BTreeSet<String>,
) -> Option<usize> {
    let opens = open.checked_sub(1).is_none_or(|prev| match &trees[prev] {
        TokenTree::Punct(_) => true,
        TokenTree::Ident(id) => ["move", "return", "async"].iter().any(|kw| id == kw),
        _ => false,
    });
    if !opens {
        return None;
    }
    let mut names = BTreeSet::new();
    for (at, tree) in trees.iter().enumerate().skip(open + 1) {
        match tree {
            TokenTree::Punct(q) if q.as_char() == '|' => {
                out.extend(names);
                return Some(at);
            }
            TokenTree::Punct(q) if q.as_char() == ';' => return None,
            TokenTree::Punct(q)
                if q.as_char() == '='
                    && q.spacing() == proc_macro2::Spacing::Joint
                    && matches!(trees.get(at + 1), Some(TokenTree::Punct(r)) if r.as_char() == '>') =>
            {
                return None;
            }
            TokenTree::Ident(id) => {
                names.insert(id.to_string());
            }
            TokenTree::Group(group) => {
                collect_idents(&group.stream().into_iter().collect::<Vec<_>>(), &mut names);
            }
            TokenTree::Punct(_) | TokenTree::Literal(_) => {}
        }
    }
    None
}

/// Whether the identifier at `trees[i]` names a free function this scan can
/// resolve by name — see [`collect_calls`] for the shapes this rejects.
///
/// [`collect_calls`]: super::calls::collect_calls
pub(super) fn is_resolvable_call(trees: &[TokenTree], i: usize) -> bool {
    let Some(prev) = i.checked_sub(1).and_then(|at| trees.get(at)) else {
        return true;
    };
    match prev {
        // `page.sidebar()`.
        TokenTree::Punct(p) if p.as_char() == '.' => false,
        // `fn helper(…)`, `struct Row(…)`.
        TokenTree::Ident(id) if DECL_KEYWORDS.contains(&id.to_string().as_str()) => false,
        // A path: resolvable only when the qualifier is a module.
        TokenTree::Punct(p) if p.as_char() == ':' => qualifier_is_module(trees, i),
        _ => true,
    }
}

/// Whether the path segment before the `::` at `trees[i - 2]` is a module
/// of this project rather than a type. Rust names modules in `snake_case` and
/// types in `UpperCamelCase`, so the leading character decides. Anything that
/// is not a plain identifier (a turbofish, `<Foo as Bar>::baz`) is not
/// resolvable. A primitive type (`str::trim`, `u32::from`) and a path into the
/// standard library (`std::mem::drop`) are not modules of this project.
pub(super) fn qualifier_is_module(trees: &[TokenTree], i: usize) -> bool {
    let segment = |at: Option<usize>| match at.and_then(|at| trees.get(at)) {
        Some(TokenTree::Ident(id)) => Some(id.to_string()),
        _ => None,
    };
    let Some(qualifier) = segment(i.checked_sub(3)) else {
        return false;
    };
    if !qualifier.chars().next().is_some_and(char::is_lowercase)
        || qualifier == "Self"
        || PRIMITIVE_TYPES.contains(&qualifier.as_str())
    {
        return false;
    }
    // Walk back to the first segment of the path.
    let mut root = (qualifier, i - 3);
    while root.1 >= 3
        && matches!(&trees[root.1 - 1], TokenTree::Punct(p) if p.as_char() == ':')
        && let Some(prev) = segment(Some(root.1 - 3))
    {
        root = (prev, root.1 - 3);
    }
    !["std", "core", "alloc"].contains(&root.0.as_str())
}

/// The primitive types, which have lower-case names like a module.
pub(super) const PRIMITIVE_TYPES: [&str; 18] = [
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64",
    "i128", "isize", "f32", "f64", "f16",
];
