//! `#[votable]` declarations and their parsing.

use syn::LitStr;

use autumn_macros_support::naming::{pascal_to_snake, pluralize_word};

/// How a `#[votable]` association aggregates its edges into the model's
/// aggregate column (#1362).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VoteAggregate {
    /// Signed up/down votes: the aggregate is `SUM(value)` over the edge
    /// table's `value_column`.
    Sum,
    /// Unary likes/bookmarks: the aggregate is `COUNT(*)` and the edge table
    /// carries no value column at all.
    Count,
}

/// A resolved `#[votable(by = <Reactor>, ...)]` declaration (#1362): the
/// reaction edge table plus the aggregate column maintained on the model.
///
/// Every field except `reactor` has a convention-derived default, so the
/// canonical declaration on a conventionally-named schema is the one-liner
/// `#[votable(by = User, aggregate = sum)]` → `votes(user_id, post_id, value)`
/// maintaining `posts.score`.
pub(super) struct VotableSpec {
    /// The reactor model type named by `by = <Model>` (e.g. `User`).
    pub(super) reactor: syn::Ident,
    /// `sum` (default) or `count`.
    pub(super) aggregate: VoteAggregate,
    /// The reaction name, default `"vote"`. Drives `table` (pluralized) and,
    /// in count mode, the `{name}_count` aggregate column.
    pub(super) name: String,
    /// The edge table, default `pluralize(name)` → `votes` / `likes`.
    pub(super) table: String,
    /// The edge column pointing at the reactor, default `{snake(by)}_id`.
    pub(super) reactor_fk: String,
    /// The edge column pointing at this model, default `{snake(Model)}_id`.
    pub(super) target_fk: String,
    /// The edge's signed value column, default `value` — `None` in count mode,
    /// whose edge rows are pure membership and store no value.
    pub(super) value_column: Option<String>,
    /// The aggregate column on *this* model, default `score` (sum) /
    /// `{name}_count` (count).
    pub(super) column: String,
}

/// Reject a `#[votable(key = value)]` value that is not a plain Rust
/// identifier.
///
/// Every name-shaped value in the attribute is spliced into generated code
/// through `format_ident!` — as a table/column ident inside the hidden
/// `diesel::table!` declarations, or (for `name`) as a fragment of the hidden
/// module ident. `format_ident!` **panics** on a non-identifier, and a
/// proc-macro panic reaches the user as an opaque "proc macro panicked" with no
/// span pointing at the mistake. A raw identifier (`r#type`) does not panic but
/// renders its `r#` prefix into the generated name, silently producing a
/// column/table that cannot exist. Both are rejected here, spanned on the
/// offending value.
///
/// # Errors
///
/// Returns a [`syn::Error`] naming the value and the key it was given for.
pub(super) fn check_votable_ident_value(
    key: &syn::Ident,
    value: &str,
    span: proc_macro2::Span,
) -> syn::Result<()> {
    if !value.starts_with("r#") && syn::parse_str::<syn::Ident>(value).is_ok() {
        return Ok(());
    }
    Err(syn::Error::new(
        span,
        format!(
            "`{value}` is not a valid identifier for `{key} = ...` in \
             `#[votable]`: the value is spliced verbatim into generated table, \
             column and module names, so it must be a plain Rust identifier — \
             no spaces or punctuation, no leading digit, no keyword, and no \
             `r#` prefix"
        ),
    ))
}

/// Parse a single `#[votable(...)]` attribute into a resolved [`VotableSpec`].
///
/// Grammar (a `key = value` loop, each value a bare ident or a string literal;
/// there is deliberately **no** positional head — the reactor is always named,
/// because a bare `#[votable(User)]` reads ambiguously next to
/// `#[has_many(Comment)]`, where the positional argument is the association
/// *target* rather than the actor):
///
/// ```text
/// #[votable(by = User, aggregate = sum | count, name = vote, table = votes,
///           reactor_fk = user_id, target_fk = post_id,
///           value_column = value, column = score)]
/// ```
// Eight independent keys, each with its own parse + validation arm, plus the
// convention-derived defaults for the seven optional ones.
#[allow(clippy::too_many_lines)]
pub(super) fn parse_votable_attr(
    attr: &syn::Attribute,
    model_ident: &syn::Ident,
) -> syn::Result<VotableSpec> {
    use syn::parse::ParseStream;

    if matches!(attr.meta, syn::Meta::Path(_)) {
        return Err(syn::Error::new_spanned(
            attr,
            "`#[votable]` requires `by = <ReactorModel>` \
             (e.g. `#[votable(by = User)]`)",
        ));
    }

    let mut reactor: Option<syn::Ident> = None;
    let mut aggregate: Option<VoteAggregate> = None;
    let mut name: Option<String> = None;
    let mut table: Option<String> = None;
    let mut reactor_fk: Option<String> = None;
    let mut target_fk: Option<String> = None;
    let mut value_column: Option<syn::Ident> = None;
    let mut value_column_value: Option<String> = None;
    let mut column: Option<String> = None;

    // Every key already seen in *this* attribute, mapped to the value it was
    // given. A repeat would otherwise silently win last-write, so a typo'd
    // `by = A, by = B` would compile against the wrong reactor.
    let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    attr.parse_args_with(|input: ParseStream| {
        while !input.is_empty() {
            let key: syn::Ident = input.parse()?;
            input.parse::<syn::Token![=]>()?;
            // Accept either a bare identifier (`table = votes`) or a string
            // literal (`table = "votes"`), exactly like the association attrs.
            let (value_ident, value, value_span) = if input.peek(LitStr) {
                let lit: LitStr = input.parse()?;
                let span = lit.span();
                (None, lit.value(), span)
            } else {
                let ident: syn::Ident = input.parse()?;
                let span = ident.span();
                (Some(ident.clone()), ident.to_string(), span)
            };
            if let Some(previous) = seen.insert(key.to_string(), value.clone()) {
                return Err(syn::Error::new_spanned(
                    &key,
                    format!(
                        "duplicate `{key} = ...` in `#[votable]` (was \
                         `{previous}`, now `{value}`): each key may be given \
                         at most once — the later value would silently win"
                    ),
                ));
            }
            if key == "by" {
                // Every value that becomes part of a generated ident is
                // validated, so a mistake is a directed error rather than a
                // `format_ident!` panic (or, for `r#`, a garbage name).
                check_votable_ident_value(&key, &value, value_span)?;
                reactor = Some(match value_ident {
                    Some(ident) => ident,
                    None => syn::parse_str::<syn::Ident>(&value).map_err(|_| {
                        syn::Error::new_spanned(
                            &key,
                            format!("`by = \"{value}\"` is not a valid model type name"),
                        )
                    })?,
                });
            } else if key == "aggregate" {
                aggregate = Some(match value.as_str() {
                    "sum" => VoteAggregate::Sum,
                    "count" => VoteAggregate::Count,
                    other => {
                        return Err(syn::Error::new_spanned(
                            &key,
                            format!(
                                "unknown aggregate `{other}`; expected `sum` \
                                 (signed up/down votes) or `count` (unary likes)"
                            ),
                        ));
                    }
                });
            } else if key == "name" {
                // `name` feeds `format_ident!` composites (the hidden module
                // ident and the `{name}_count` aggregate column), so it is held
                // to the same identifier rule as the column names.
                check_votable_ident_value(&key, &value, value_span)?;
                name = Some(value);
            } else if key == "table" {
                check_votable_ident_value(&key, &value, value_span)?;
                table = Some(value);
            } else if key == "reactor_fk" {
                check_votable_ident_value(&key, &value, value_span)?;
                reactor_fk = Some(value);
            } else if key == "target_fk" {
                check_votable_ident_value(&key, &value, value_span)?;
                target_fk = Some(value);
            } else if key == "value_column" {
                check_votable_ident_value(&key, &value, value_span)?;
                value_column = Some(key);
                value_column_value = Some(value);
            } else if key == "column" {
                check_votable_ident_value(&key, &value, value_span)?;
                column = Some(value);
            } else {
                return Err(syn::Error::new_spanned(
                    &key,
                    "expected `by = <Model>`, `aggregate = sum|count`, \
                     `name = <ident>`, `table = <table>`, \
                     `reactor_fk = <column>`, `target_fk = <column>`, \
                     `value_column = <column>`, or \
                     `column = <aggregate_column>` in `#[votable]`",
                ));
            }
            if input.peek(syn::Token![,]) {
                input.parse::<syn::Token![,]>()?;
            } else {
                break;
            }
        }
        Ok(())
    })?;

    let Some(reactor) = reactor else {
        return Err(syn::Error::new_spanned(
            attr,
            "`#[votable]` requires `by = <ReactorModel>` \
             (e.g. `#[votable(by = User)]`)",
        ));
    };
    let aggregate = aggregate.unwrap_or(VoteAggregate::Sum);

    if aggregate == VoteAggregate::Count
        && let Some(key) = value_column
    {
        return Err(syn::Error::new_spanned(
            key,
            "`value_column = ...` has no meaning with `aggregate = count`: a \
             count reaction's edge table stores no value column, its rows are \
             pure membership — use `aggregate = sum` (signed values) or drop \
             the key",
        ));
    }

    let name = name.unwrap_or_else(|| "vote".to_owned());
    let table = table.unwrap_or_else(|| pluralize_word(&name));
    let reactor_fk =
        reactor_fk.unwrap_or_else(|| format!("{}_id", pascal_to_snake(&reactor.to_string())));
    let target_fk =
        target_fk.unwrap_or_else(|| format!("{}_id", pascal_to_snake(&model_ident.to_string())));
    let value_column = match aggregate {
        VoteAggregate::Sum => Some(value_column_value.unwrap_or_else(|| "value".to_owned())),
        VoteAggregate::Count => None,
    };
    let column = column.unwrap_or_else(|| match aggregate {
        VoteAggregate::Sum => "score".to_owned(),
        VoteAggregate::Count => format!("{name}_count"),
    });

    Ok(VotableSpec {
        reactor,
        aggregate,
        name,
        table,
        reactor_fk,
        target_fk,
        value_column,
        column,
    })
}

/// Resolve the (at most one) `#[votable]` declaration on a model's outer
/// attributes.
///
/// A second `#[votable]` is a directed compile error rather than a silently
/// dropped declaration: both would generate the same `{Model}Reactions` trait
/// with the same `react`/`reaction_of` methods.
///
/// # Errors
///
/// Returns a [`syn::Error`] when more than one `#[votable]` is declared, or
/// when the single declaration fails [`parse_votable_attr`]'s validation.
pub(super) fn resolve_votable(
    model_ident: &syn::Ident,
    attrs: &[syn::Attribute],
) -> syn::Result<Option<VotableSpec>> {
    let mut found: Option<&syn::Attribute> = None;
    for attr in attrs {
        if !is_votable_attr(attr) {
            continue;
        }
        if found.is_some() {
            return Err(syn::Error::new_spanned(
                attr,
                "at most one `#[votable]` per model: the generated \
                 `{Model}Reactions` trait's `react`/`reaction_of` methods would \
                 otherwise collide (multiple reaction kinds per model are not \
                 yet supported — see \
                 https://github.com/autumn-foundation/autumn/issues/1362)",
            ));
        }
        found = Some(attr);
    }
    found
        .map(|attr| parse_votable_attr(attr, model_ident))
        .transpose()
}

/// Whether an attribute is the `#[votable]` declaration consumed by `#[model]`
/// (and therefore must not be re-emitted onto the Diesel struct, where it
/// would fail with "cannot find attribute `votable` in this scope").
pub(super) fn is_votable_attr(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("votable")
}
