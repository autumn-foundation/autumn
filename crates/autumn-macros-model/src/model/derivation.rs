//! `#[derivation]` declarations and their parsing.

use syn::LitStr;

use autumn_macros_support::naming::{infer_table_name, pascal_to_snake};

use super::associations::{AssocKind, Association, check_column_ident, counter_cache_column};
use super::columns::unraw_ident;

// ── `#[derivation]` (#1769) ──────────────────────────────────────────────
//
// A derivation is a counter cache with a filter and a contribution: the same
// `CounterCacheSpec` maintains it, so every generated mutation path keeps it
// current for free. One filter declaration is lowered twice — to a Rust
// predicate for the record-shaped paths and to a SQL predicate for the
// set-based ones — because a divergence between the two is drift.

/// How a `#[derivation]` folds qualifying child rows into the parent column.
#[derive(Clone, Debug)]
pub(super) enum DerivationTransform {
    /// `transform = count` (the default): a qualifying row contributes 1.
    Count,
    /// `transform = sum(<field>)`: a qualifying row contributes that field.
    Sum {
        /// The summed child column, which must be a non-nullable integer
        /// field. Raw-identifier prefixes are already stripped.
        field: String,
        /// Span of the field name, for the type diagnostics raised later.
        span: proc_macro2::Span,
    },
}

impl DerivationTransform {
    /// The canonical spelling recorded in the emitted `DerivationDef`.
    pub(super) fn as_source(&self) -> String {
        match self {
            Self::Count => "count".to_owned(),
            Self::Sum { field, .. } => format!("sum({field})"),
        }
    }
}

/// A parsed `#[derivation(Parent, column = "...", ...)]` declaration.
///
/// Parsing needs only the attribute; resolving the foreign key needs the
/// model's associations, and lowering the filter needs its fields, so both
/// happen later.
#[derive(Clone)]
pub(super) struct DerivationDecl {
    /// The parent model type carrying the maintained column.
    pub(super) target: syn::Ident,
    /// The maintained column on the parent. Always a plain identifier.
    pub(super) column: String,
    /// The aggregate. Defaults to `count`.
    pub(super) transform: DerivationTransform,
    /// The `filter = <expr>` predicate, if any.
    pub(super) filter: Option<syn::Expr>,
    /// The `fk = <column>` override. `None` means the convention applies.
    explicit_fk: Option<String>,
    /// The parent's tenant-discriminator column, from `tenant = "<column>"`.
    /// Same semantics — and same reason to be explicit — as
    /// `counter_cache_tenant`.
    pub(super) tenant_column: Option<String>,
    /// The `name = "<name>"` override. `None` means
    /// `{parent_table}.{column}`.
    pub(super) name: Option<String>,
    /// The `parent_table = "<table>"` override. `None` means the table name
    /// inferred from the parent type.
    parent_table: Option<String>,
    /// The `parent_pk = "<column>"` override (#2662). `None` means `"id"`.
    ///
    /// The parent's physical primary-key column, which the maintenance SQL
    /// interpolates straight into `WHERE <parent>.<parent_pk> = ...`. The
    /// macro cannot see the parent's `#[id]` field or its
    /// `#[diesel(column_name)]` from the child, so a differently-keyed parent
    /// names its key explicitly rather than failing at runtime against a
    /// column that does not exist. The `check_column_ident` gate applies: the
    /// value is spliced verbatim into SQL.
    parent_pk: Option<String>,
    /// Span of the attribute, for diagnostics raised after parsing.
    pub(super) span: proc_macro2::Span,
}

/// Whether an attribute is a `#[derivation(...)]` declaration consumed by
/// `#[model]` (and therefore must not be re-emitted onto the Diesel struct).
pub(super) fn is_derivation_attr(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("derivation")
}

/// Parse the value after `transform =`: `count`, or `sum(<field>)`.
pub(super) fn parse_derivation_transform(
    input: syn::parse::ParseStream,
) -> syn::Result<DerivationTransform> {
    let kind: syn::Ident = input.parse()?;
    if kind == "count" {
        return Ok(DerivationTransform::Count);
    }
    if kind == "sum" {
        let inner;
        syn::parenthesized!(inner in input);
        let field: syn::Ident = inner.parse()?;
        // `sum(score + bonus)` or `sum(score, bonus)` must not be read as
        // `sum(score)`: the maintained aggregate would differ from what the
        // source says, silently.
        if !inner.is_empty() {
            return Err(inner.error(
                "`sum(...)` takes exactly one field name: an expression, a second field or \
                 anything else after it is not part of the derivation grammar",
            ));
        }
        return Ok(DerivationTransform::Sum {
            // The unraw name: `r#match` is the Rust spelling of column
            // `match`, and the contribution SQL names the column.
            field: unraw_ident(&field),
            span: field.span(),
        });
    }
    Err(syn::Error::new_spanned(
        &kind,
        format!("unknown transform `{kind}`; expected `count` or `sum(<field>)`"),
    ))
}

/// Record one `#[derivation(...)]` key, rejecting a second spelling of it.
///
/// A repeated key would silently keep one value and drop the other, so the
/// second is an error at its own span.
pub(super) fn set_derivation_key<T>(
    slot: &mut Option<T>,
    key: &syn::Ident,
    value: T,
) -> syn::Result<()> {
    if slot.is_some() {
        return Err(syn::Error::new_spanned(
            key,
            format!(
                "duplicate `{key} = ...` in `#[derivation(...)]`: each key may \
                 appear once, and a repeat would silently drop one of the two \
                 values"
            ),
        ));
    }
    *slot = Some(value);
    Ok(())
}

/// The largest `name = "..."` a derivation may carry.
///
/// The name is the primary key of the `_autumn_derivations` state row and the
/// key of the actuator report, so it stays short enough to index and read.
pub(super) const DERIVATION_NAME_MAX_BYTES: usize = 128;
/// Must match `autumn_web::derivation::PARKING_PREFIX`.
pub(super) const DERIVATION_PARKING_PREFIX: &str = "parked::";

/// Reject a `name = "..."` that cannot serve as a registry key.
pub(super) fn check_derivation_name(key: &syn::Ident, value: &str) -> syn::Result<()> {
    let reason = if value.is_empty() {
        "it must not be empty"
    } else if value.len() > DERIVATION_NAME_MAX_BYTES {
        "it must be at most 128 bytes"
    } else if value.chars().any(char::is_control) {
        "it must not contain control characters"
    } else if value.starts_with(DERIVATION_PARKING_PREFIX) {
        // `ensure_derivations` parks a row being adopted by a renamed
        // derivation under this prefix between its two passes.
        "the `parked::` prefix is reserved for the framework"
    } else {
        return Ok(());
    };
    Err(syn::Error::new_spanned(
        key,
        format!(
            "`{value}` is not a valid `name = \"<name>\"` for a \
             `#[derivation]`: {reason}. The name is the primary key of the \
             `_autumn_derivations` state row and the key of the \
             `/actuator/derivations` report"
        ),
    ))
}

/// Parse one `#[derivation(Parent, ...)]` attribute body.
#[allow(clippy::too_many_lines)]
pub(super) fn parse_derivation_attr(attr: &syn::Attribute) -> syn::Result<DerivationDecl> {
    use syn::parse::ParseStream;

    let span = attr
        .path()
        .get_ident()
        .map_or_else(proc_macro2::Span::call_site, syn::Ident::span);

    let (
        target,
        column,
        transform,
        filter,
        explicit_fk,
        tenant_column,
        name,
        parent_table,
        parent_pk,
    ) = attr.parse_args_with(|input: ParseStream| {
        let target: syn::Ident = input.parse()?;
        let mut column: Option<String> = None;
        let mut transform: Option<DerivationTransform> = None;
        let mut filter: Option<syn::Expr> = None;
        let mut explicit_fk: Option<String> = None;
        let mut tenant_column: Option<String> = None;
        let mut name: Option<String> = None;
        let mut parent_table: Option<String> = None;
        let mut parent_pk: Option<String> = None;
        while input.peek(syn::Token![,]) {
            input.parse::<syn::Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let key: syn::Ident = input.parse()?;
            input.parse::<syn::Token![=]>()?;
            if key == "transform" {
                set_derivation_key(&mut transform, &key, parse_derivation_transform(input)?)?;
                continue;
            }
            if key == "filter" {
                set_derivation_key(&mut filter, &key, input.parse()?)?;
                continue;
            }
            // Every remaining key takes a bare identifier or a string
            // literal, the same pair the association attributes accept.
            // A bare identifier drops its raw prefix: `r#type` is the Rust
            // spelling of column `type`.
            let value = if input.peek(LitStr) {
                input.parse::<LitStr>()?.value()
            } else {
                unraw_ident(&input.parse::<syn::Ident>()?)
            };
            if key == "column" {
                check_column_ident(&key, "column", &value)?;
                set_derivation_key(&mut column, &key, value)?;
            } else if key == "fk" {
                // Checked before `format_ident!` sees it: an invalid
                // identifier there panics with no span.
                check_column_ident(&key, "fk", &value)?;
                set_derivation_key(&mut explicit_fk, &key, value)?;
            } else if key == "tenant" {
                check_column_ident(&key, "tenant", &value)?;
                set_derivation_key(&mut tenant_column, &key, value)?;
            } else if key == "parent_table" {
                check_column_ident(&key, "parent_table", &value)?;
                set_derivation_key(&mut parent_table, &key, value)?;
            } else if key == "parent_pk" {
                // The value is interpolated verbatim into the maintenance
                // SQL, so the same plain-identifier gate as `parent_table`
                // applies.
                check_column_ident(&key, "parent_pk", &value)?;
                set_derivation_key(&mut parent_pk, &key, value)?;
            } else if key == "name" {
                check_derivation_name(&key, &value)?;
                set_derivation_key(&mut name, &key, value)?;
            } else {
                return Err(syn::Error::new_spanned(
                    &key,
                    "expected `column = \"<column>\"`, `transform = count` / \
                         `transform = sum(<field>)`, `filter = <expr>`, \
                         `fk = <column>`, `tenant = \"<column>\"`, \
                         `parent_table = \"<table>\"`, `parent_pk = \
                         \"<column>\"`, or `name = \"<name>\"` in \
                         `#[derivation(...)]`",
                ));
            }
        }
        Ok((
            target,
            column,
            transform,
            filter,
            explicit_fk,
            tenant_column,
            name,
            parent_table,
            parent_pk,
        ))
    })?;

    let Some(column) = column else {
        return Err(syn::Error::new(
            span,
            "`#[derivation(...)]` requires `column = \"<column>\"`: the column \
             on the parent this derivation maintains",
        ));
    };

    Ok(DerivationDecl {
        target,
        column,
        transform: transform.unwrap_or(DerivationTransform::Count),
        filter,
        explicit_fk,
        tenant_column,
        name,
        parent_table,
        parent_pk,
        span,
    })
}

/// Collect and validate every `#[derivation]` on a model, in source order.
pub(super) fn resolve_derivations(
    model_ident: &syn::Ident,
    attrs: &[syn::Attribute],
    assocs: &[Association],
) -> syn::Result<Vec<DerivationDecl>> {
    let mut out = Vec::new();
    for attr in attrs {
        if !is_derivation_attr(attr) {
            continue;
        }
        out.push(parse_derivation_attr(attr)?);
    }
    check_derivation_collisions(model_ident, assocs, &out)?;
    Ok(out)
}

/// The parent table this derivation maintains: the explicit
/// `parent_table = "..."`, else the name inferred from the parent type.
///
/// The override exists for a parent that carries `#[model(table = "...")]`,
/// which this macro cannot see from the child.
pub(super) fn derivation_parent_table(decl: &DerivationDecl) -> String {
    decl.parent_table
        .clone()
        .unwrap_or_else(|| infer_table_name(&decl.target))
}

/// The derivation's registry name: the explicit `name = "..."`, else
/// `{parent_table}.{column}`.
pub(super) fn derivation_name(decl: &DerivationDecl, parent_table: &str) -> String {
    decl.name
        .clone()
        .unwrap_or_else(|| format!("{parent_table}.{}", decl.column))
}

/// The child column holding the parent's id: the explicit `fk = <column>`,
/// else the `#[belongs_to]` leg pointing at the same parent type, else the
/// `{snake(Parent)}_id` convention.
///
/// Preferring the association keeps a model with `#[belongs_to(Post, fk =
/// article_id)]` from needing to repeat the column on every derivation.
pub(super) fn derivation_fk(
    model_ident: &syn::Ident,
    decl: &DerivationDecl,
    assocs: &[Association],
) -> syn::Result<String> {
    if let Some(fk) = decl.explicit_fk.clone() {
        return Ok(fk);
    }
    let legs: Vec<&Association> = assocs
        .iter()
        .filter(|a| {
            a.kind == AssocKind::BelongsTo && a.target == decl.target && a.through.is_none()
        })
        .collect();
    // Two legs to one parent (`Message` -> `sender` / `recipient`) give no
    // ground to prefer either key, and guessing would count the wrong parent.
    if legs.len() > 1 {
        let listed = legs
            .iter()
            .map(|a| format!("`{}`", a.fk))
            .collect::<Vec<_>>()
            .join(", ");
        let target = &decl.target;
        return Err(syn::Error::new(
            decl.span,
            format!(
                "`#[derivation({target}, ...)]` cannot pick a foreign key: \
                 model `{model_ident}` has {} `#[belongs_to({target})]` legs \
                 ({listed}). Name the one this derivation counts with \
                 `fk = <column>`",
                legs.len()
            ),
        ));
    }
    if let Some(assoc) = legs.first() {
        return Ok(assoc.fk.clone());
    }
    Ok(format!("{}_id", pascal_to_snake(&decl.target.to_string())))
}

/// The parent key column a `#[derivation]` addresses: its own `parent_pk`,
/// else the `references` of the `#[belongs_to]` leg it counts through. Naming
/// both with different values is an error.
pub(super) fn derivation_parent_pk(
    decl: &DerivationDecl,
    assocs: &[Association],
    fk: &str,
) -> syn::Result<Option<String>> {
    let inherited = assocs
        .iter()
        .find(|a| {
            a.kind == AssocKind::BelongsTo
                && a.target == decl.target
                && a.through.is_none()
                && a.fk == fk
        })
        .and_then(|a| a.references.as_deref());
    match (decl.parent_pk.as_deref(), inherited) {
        (Some(pk), Some(refs)) if pk != refs => Err(syn::Error::new(
            decl.span,
            format!(
                "`parent_pk = \"{pk}\"` conflicts with `references = \"{refs}\"` \
                 on the `#[belongs_to({})]` it counts through (`parent_pk` on its \
                 `counter_cache` counts as `references`): name the key once",
                decl.target
            ),
        )),
        (Some(pk), _) => Ok(Some(pk.to_owned())),
        (None, inherited) => Ok(inherited.map(ToOwned::to_owned)),
    }
}

/// Reject a `#[derivation]` that maintains a `(parent table, column)` pair
/// another derivation — or a counter cache — on the same model already
/// maintains.
///
/// Both would move the one column on every insert, double-counting silently
/// and permanently. This is the same hazard `check_counter_cache_collisions`
/// guards, over the union of both declaration kinds.
pub(super) fn check_derivation_collisions(
    model_ident: &syn::Ident,
    assocs: &[Association],
    derivations: &[DerivationDecl],
) -> syn::Result<()> {
    // The flag records whether the pair came from a counter cache, so the
    // error can name the declaration to change.
    let mut seen: Vec<((String, String), bool)> = Vec::new();
    for assoc in assocs {
        if let Some(column) = counter_cache_column(model_ident, assoc) {
            seen.push(((infer_table_name(&assoc.target), column), true));
        }
    }
    for decl in derivations {
        let parent_table = derivation_parent_table(decl);
        let key = (parent_table.clone(), decl.column.clone());
        if let Some((_, from_counter_cache)) = seen.iter().find(|(seen_key, _)| *seen_key == key) {
            let column = &decl.column;
            // Two spellings, so the derivation/derivation case does not read
            // "a `#[derivation]` and another `#[derivation]`".
            let subject = if *from_counter_cache {
                format!(
                    "a `#[derivation]` and a `counter_cache` association on \
                     `{model_ident}`"
                )
            } else {
                format!("two `#[derivation]`s on `{model_ident}`")
            };
            return Err(syn::Error::new(
                decl.span,
                format!(
                    "{subject} both maintain `{parent_table}.{column}`, so \
                     every insert would count twice: give one of them a \
                     different `column = \"<column>\"`"
                ),
            ));
        }
        seen.push((key, false));
    }
    Ok(())
}
