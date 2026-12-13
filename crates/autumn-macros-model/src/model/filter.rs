//! Filter expression lowering to SQL.

use proc_macro2::TokenStream;
use quote::quote;
use syn::LitStr;

use super::associations::option_inner;
use super::columns::{field_has_diesel_column_name, unraw_ident};

/// The scalar shape a field must have to appear in a derivation filter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum FilterScalar {
    Bool,
    Int,
    Str,
}

/// A filterable child field: its scalar kind, and whether it is `Option<T>`
/// (NULL-able, so the Rust lowering has to match SQL's NULL semantics).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct FilterField {
    kind: FilterScalar,
    optional: bool,
    /// Whether the field carries `#[diesel(column_name = ...)]`, which renames
    /// the database column out from under the Rust field name.
    renamed: bool,
}

/// Every named field of the child model, mapped to its filter classification.
/// `None` marks a field whose type the grammar does not support, so naming it
/// yields a type error rather than "not a field".
pub(super) type FilterFields = std::collections::BTreeMap<String, Option<FilterField>>;

/// Classify a field type for the filter grammar, or `None` if unsupported.
///
/// Matches the LAST path segment, so every spelling of a type takes the same
/// arm (`String`, `std::string::String`, `Option<i64>`,
/// `::core::option::Option<i64>`).
pub(super) fn classify_filter_field(field: &syn::Field) -> Option<FilterField> {
    let ty = &field.ty;
    let (inner, optional) = option_inner(ty).map_or((ty, false), |inner| (inner, true));
    let syn::Type::Path(path) = inner else {
        return None;
    };
    let kind = match path.path.segments.last()?.ident.to_string().as_str() {
        "bool" => FilterScalar::Bool,
        "i8" | "i16" | "i32" | "i64" => FilterScalar::Int,
        "String" => FilterScalar::Str,
        _ => return None,
    };
    Some(FilterField {
        kind,
        optional,
        renamed: field_has_diesel_column_name(field),
    })
}

/// The body of a `fn(&Model) -> Option<String>` reading `field` as text, the
/// way the database spells `CAST(<column> AS TEXT)` for an integer or string
/// column: `Some(field.to_string())`, or the `Option` forwarded.
///
/// `None` for a field of any other type (or an unnamed one): a leg whose
/// tenant the maintenance cannot read as text stays exactly as it was, and a
/// `#[derivation]` rejects such a tenant field outright.
pub(super) fn tenant_text_body(field: &syn::Field) -> Option<TokenStream> {
    let ident = field.ident.as_ref()?;
    let classified = classify_filter_field(field)?;
    if classified.kind == FilterScalar::Bool {
        return None;
    }
    Some(if classified.optional {
        quote! {
            __autumn_cc_record
                .#ident
                .as_ref()
                .map(::std::string::ToString::to_string)
        }
    } else {
        quote! {
            ::core::option::Option::Some(::std::string::ToString::to_string(
                &__autumn_cc_record.#ident,
            ))
        }
    })
}

/// Build the filter classification map for a model's fields.
pub(super) fn filter_field_map(all_fields: &[&syn::Field]) -> FilterFields {
    all_fields
        .iter()
        .filter_map(|field| {
            field
                .ident
                .as_ref()
                .map(|ident| (ident.to_string(), classify_filter_field(field)))
        })
        .collect()
}

/// One filter declaration, lowered twice: a Rust predicate over `__r: &Model`
/// and the matching SQL predicate over the `{c}` child alias placeholder.
#[derive(Debug)]
pub(super) struct LoweredFilter {
    pub(super) rust: TokenStream,
    pub(super) sql: String,
}

/// The grammar rejection, listing what a filter may contain.
pub(super) fn filter_grammar_error<T: quote::ToTokens>(tokens: T) -> syn::Error {
    syn::Error::new_spanned(
        tokens,
        "unsupported expression in `#[derivation(filter = ...)]`; the grammar \
         accepts `field` and `!field` (bool fields), `field OP <literal>` with \
         OP one of `==` `!=` `<` `<=` `>` `>=` and an integer, bool or string \
         literal, `field.is_some()`, `field.is_none()`, `a && b`, and \
         parentheses",
    )
}

/// The SQL spelling of a comparison operator, or `None` if the operator is
/// outside the grammar.
pub(super) const fn sql_comparison_op(op: &syn::BinOp) -> Option<&'static str> {
    Some(match op {
        syn::BinOp::Eq(_) => "=",
        syn::BinOp::Ne(_) => "<>",
        syn::BinOp::Lt(_) => "<",
        syn::BinOp::Le(_) => "<=",
        syn::BinOp::Gt(_) => ">",
        syn::BinOp::Ge(_) => ">=",
        _ => return None,
    })
}

/// A literal on the right of a filter comparison.
pub(super) enum FilterLiteral {
    /// An integer literal, with its Rust tokens (a leading `-` included) and
    /// its SQL text.
    Int {
        tokens: TokenStream,
        sql: String,
    },
    Bool(bool),
    Str(LitStr),
}

impl FilterLiteral {
    /// How the literal is named in a type-mismatch diagnostic.
    const fn describe(&self) -> &'static str {
        match self {
            Self::Int { .. } => "an integer",
            Self::Bool(_) => "a bool",
            Self::Str(_) => "a string",
        }
    }
}

/// Extract the literal on the right of a filter comparison.
///
/// Floats are rejected by name: a Rust `f64` comparison and a SQL numeric
/// comparison round differently, so the two lowerings could disagree.
pub(super) fn filter_literal(expr: &syn::Expr) -> syn::Result<FilterLiteral> {
    match expr {
        syn::Expr::Paren(paren) => filter_literal(&paren.expr),
        syn::Expr::Group(group) => filter_literal(&group.expr),
        syn::Expr::Lit(syn::ExprLit { lit, .. }) => match lit {
            syn::Lit::Int(value) => Ok(FilterLiteral::Int {
                tokens: quote! { #value },
                sql: value.base10_digits().to_owned(),
            }),
            syn::Lit::Bool(value) => Ok(FilterLiteral::Bool(value.value)),
            syn::Lit::Str(value) => Ok(FilterLiteral::Str(value.clone())),
            syn::Lit::Float(value) => Err(filter_float_error(value)),
            other => Err(filter_grammar_error(other)),
        },
        syn::Expr::Unary(syn::ExprUnary {
            op: syn::UnOp::Neg(_),
            expr: inner,
            ..
        }) => match &**inner {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Int(value),
                ..
            }) => Ok(FilterLiteral::Int {
                tokens: quote! { -#value },
                sql: format!("-{}", value.base10_digits()),
            }),
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Float(value),
                ..
            }) => Err(filter_float_error(value)),
            other => Err(filter_grammar_error(other)),
        },
        other => Err(filter_grammar_error(other)),
    }
}

/// The float rejection, shared by the signed and unsigned literal arms.
pub(super) fn filter_float_error<T: quote::ToTokens>(tokens: T) -> syn::Error {
    syn::Error::new_spanned(
        tokens,
        "float literals are not supported in `#[derivation(filter = ...)]`: a \
         Rust float comparison and a SQL numeric comparison round differently, \
         so the two lowerings of one filter could disagree — compare an \
         integer column instead",
    )
}

/// The SQL text of a string literal: single-quoted, with `'` doubled.
///
/// A brace is rejected because `{c}` in the emitted SQL is the child-alias
/// placeholder the runtime substitutes. Letting a literal carry a brace would
/// let it forge one.
///
/// A backslash, a NUL and any other control character are rejected too. `'`
/// doubling is the whole escape rule for a standard SQL literal, but some
/// backends read a backslash as an escape, and a control character in a
/// statement is unreadable in a log. A `;` or a `--` needs no rejection: both
/// are inert inside a quoted literal.
pub(super) fn filter_sql_string(lit: &LitStr) -> syn::Result<String> {
    let value = lit.value();
    if value.contains('{') || value.contains('}') {
        return Err(syn::Error::new_spanned(
            lit,
            "a `{` or `}` is not allowed in a `#[derivation(filter = ...)]` \
             string literal: `{c}` in the emitted SQL is the child-alias \
             placeholder the runtime substitutes, and a literal brace could \
             forge one",
        ));
    }
    if value.contains('\\') || value.chars().any(char::is_control) {
        return Err(syn::Error::new_spanned(
            lit,
            "a backslash, a NUL or a control character is not allowed in a \
             `#[derivation(filter = ...)]` string literal: the literal is \
             spliced into SQL as a quoted constant, `''` is the only escape \
             every backend agrees on, and a control character makes the \
             statement unreadable in a log",
        ));
    }
    Ok(format!("'{}'", value.replace('\'', "''")))
}

/// Resolve a bare field reference in a filter to its name and classification.
pub(super) fn filter_field(
    expr: &syn::Expr,
    model_ident: &syn::Ident,
    fields: &FilterFields,
) -> syn::Result<(syn::Ident, FilterField)> {
    let syn::Expr::Path(path) = expr else {
        return Err(filter_grammar_error(expr));
    };
    if path.qself.is_some() || path.path.leading_colon.is_some() || path.path.segments.len() != 1 {
        return Err(filter_grammar_error(expr));
    }
    let segment = &path.path.segments[0];
    if !matches!(segment.arguments, syn::PathArguments::None) {
        return Err(filter_grammar_error(expr));
    }
    let ident = segment.ident.clone();
    let name = ident.to_string();
    match fields.get(&name) {
        None => Err(syn::Error::new_spanned(
            &ident,
            format!(
                "`{name}` is not a field of model `{model_ident}`, so it cannot \
                 appear in `#[derivation(filter = ...)]`"
            ),
        )),
        Some(None) => Err(syn::Error::new_spanned(
            &ident,
            format!(
                "field `{name}` of model `{model_ident}` has a type the \
                 derivation filter grammar does not support; a filter accepts \
                 `bool`, integer and `String` fields, and their `Option<...>` \
                 forms"
            ),
        )),
        // The lowering names the column after the Rust field, so a renamed
        // database column would be spliced under a name the table does not
        // have. Same rule, and same reason, as `#[translatable]`.
        Some(Some(field)) if field.renamed => Err(syn::Error::new_spanned(
            &ident,
            format!(
                "field `{name}` of model `{model_ident}` carries \
                 `#[diesel(column_name = ...)]`, so it cannot appear in \
                 `#[derivation(filter = ...)]`: the filter is lowered to SQL \
                 that names the column after the Rust field. Name the Rust \
                 field after the column instead"
            ),
        )),
        Some(Some(field)) => Ok((ident, *field)),
    }
}

/// Lower a bare (or negated) bool field condition.
pub(super) fn lower_filter_bool(
    expr: &syn::Expr,
    negated: bool,
    model_ident: &syn::Ident,
    fields: &FilterFields,
) -> syn::Result<LoweredFilter> {
    let (ident, field) = filter_field(expr, model_ident, fields)?;
    if field.kind != FilterScalar::Bool {
        return Err(syn::Error::new_spanned(
            &ident,
            format!(
                "`{ident}` is not a `bool` field, so it cannot stand alone as a \
                 derivation filter condition — compare it, e.g. \
                 `{ident} == <literal>`"
            ),
        ));
    }
    let column = unraw_ident(&ident);
    // A NULL bool is counted by nobody, matching SQL: `NULL = TRUE` is NULL,
    // which the WHERE clause treats as false.
    let wanted = !negated;
    let rust = if field.optional {
        quote! { __r.#ident == ::core::option::Option::Some(#wanted) }
    } else if negated {
        quote! { !__r.#ident }
    } else {
        quote! { __r.#ident }
    };
    let keyword = if negated { "FALSE" } else { "TRUE" };
    Ok(LoweredFilter {
        rust,
        sql: format!("{{c}}.\"{column}\" = {keyword}"),
    })
}

/// Lower `field.is_some()` / `field.is_none()` to a NULL predicate.
pub(super) fn lower_filter_probe(
    call: &syn::ExprMethodCall,
    model_ident: &syn::Ident,
    fields: &FilterFields,
) -> syn::Result<LoweredFilter> {
    if !call.args.is_empty() || call.turbofish.is_some() {
        return Err(filter_grammar_error(call));
    }
    let method = call.method.to_string();
    let is_none = match method.as_str() {
        "is_some" => false,
        "is_none" => true,
        _ => return Err(filter_grammar_error(call)),
    };
    let (ident, field) = filter_field(&call.receiver, model_ident, fields)?;
    if !field.optional {
        return Err(syn::Error::new_spanned(
            &call.method,
            format!(
                "`{ident}` is not an `Option<...>` field of model \
                 `{model_ident}`, so `{method}()` is a constant — drop the \
                 condition"
            ),
        ));
    }
    let column = unraw_ident(&ident);
    let probe = &call.method;
    let predicate = if is_none { "IS NULL" } else { "IS NOT NULL" };
    Ok(LoweredFilter {
        rust: quote! { __r.#ident.#probe() },
        sql: format!("{{c}}.\"{column}\" {predicate}"),
    })
}

/// Lower `field OP <literal>`.
///
/// An `Option<T>` field lowers so that a NULL row is excluded, which is what
/// SQL already does: every comparison against NULL is NULL, and a WHERE clause
/// drops it.
pub(super) fn lower_filter_comparison(
    binary: &syn::ExprBinary,
    model_ident: &syn::Ident,
    fields: &FilterFields,
) -> syn::Result<LoweredFilter> {
    let Some(sql_op) = sql_comparison_op(&binary.op) else {
        // Spanned on the operator, not the whole expression: the operator is
        // the part to change.
        return Err(filter_grammar_error(binary.op));
    };
    let (ident, field) = filter_field(&binary.left, model_ident, fields)?;
    let literal = filter_literal(&binary.right)?;
    let column = unraw_ident(&ident);
    let is_eq = matches!(binary.op, syn::BinOp::Eq(_));
    let ordering = !is_eq && !matches!(binary.op, syn::BinOp::Ne(_));
    let op = &binary.op;
    match (field.kind, &literal) {
        (FilterScalar::Bool, FilterLiteral::Bool(value)) => {
            if ordering {
                return Err(filter_grammar_error(binary));
            }
            // `f == true` is the bare condition and `f == false` its negation,
            // so both share one lowering with `f` / `!f`.
            lower_filter_bool(&binary.left, is_eq != *value, model_ident, fields)
        }
        (FilterScalar::Int, FilterLiteral::Int { tokens, sql }) => {
            let rust = if field.optional {
                quote! { __r.#ident.is_some_and(|__v| __v #op #tokens) }
            } else {
                quote! { __r.#ident #op #tokens }
            };
            Ok(LoweredFilter {
                rust,
                sql: format!("{{c}}.\"{column}\" {sql_op} {sql}"),
            })
        }
        (FilterScalar::Str, FilterLiteral::Str(lit)) => {
            if ordering {
                return Err(syn::Error::new_spanned(
                    op,
                    format!(
                        "ordering comparisons on a string field are not \
                         supported in a derivation filter: Rust compares bytes \
                         and SQL compares by collation, so the two lowerings of \
                         one filter would disagree — compare `{ident}` with \
                         `==` or `!=`"
                    ),
                ));
            }
            let sql_literal = filter_sql_string(lit)?;
            let rust = match (field.optional, is_eq) {
                (false, _) => quote! { __r.#ident #op #lit },
                (true, true) => {
                    quote! { __r.#ident.as_deref() == ::core::option::Option::Some(#lit) }
                }
                // `as_deref() != Some(s)` would count a NULL row, but SQL's
                // `col <> 's'` is NULL for a NULL column and excludes it.
                (true, false) => {
                    quote! { __r.#ident.as_deref().is_some_and(|__v| __v != #lit) }
                }
            };
            // `{bin}` resolves to the backend's bytewise collation (`COLLATE
            // "C"`, `COLLATE BINARY`): Rust compares bytes, and a `NOCASE`
            // column would otherwise make SQL call `"PUB"` and `'pub'` equal
            // where the Rust lowering of the same filter does not, so the
            // record paths and the set-based paths would disagree. The cast
            // covers Postgres `citext`, whose own equality operator folds case
            // whatever the collation says: as `TEXT` the comparison is the
            // plain one the collation governs. On SQLite the cast is a no-op.
            Ok(LoweredFilter {
                rust,
                sql: format!("CAST({{c}}.\"{column}\" AS TEXT) {sql_op} {sql_literal} {{bin}}"),
            })
        }
        (kind, literal) => {
            let expected = match kind {
                FilterScalar::Bool => "a `bool`",
                FilterScalar::Int => "an integer",
                FilterScalar::Str => "a string",
            };
            Err(syn::Error::new_spanned(
                &binary.right,
                format!(
                    "`{ident}` is {expected} field of model `{model_ident}`, so \
                     it cannot be compared with {} literal in a derivation \
                     filter",
                    literal.describe()
                ),
            ))
        }
    }
}

/// Whether a filter expression names `field` anywhere: as a bare operand, the
/// receiver of a NULL probe, or a side of a comparison or `&&`.
pub(super) fn expr_mentions_field(expr: &syn::Expr, field: &str) -> bool {
    match expr {
        syn::Expr::Path(path) => path
            .path
            .get_ident()
            .is_some_and(|ident| unraw_ident(ident) == field),
        syn::Expr::Paren(paren) => expr_mentions_field(&paren.expr, field),
        syn::Expr::Unary(unary) => expr_mentions_field(&unary.expr, field),
        syn::Expr::Binary(binary) => {
            expr_mentions_field(&binary.left, field) || expr_mentions_field(&binary.right, field)
        }
        syn::Expr::MethodCall(call) => expr_mentions_field(&call.receiver, field),
        _ => false,
    }
}

/// Lower one filter expression to its Rust and SQL forms.
///
/// Parentheses are transparent: `a && b` already parenthesises both sides in
/// both lowerings, so grouping never changes the meaning.
pub(super) fn lower_filter(
    expr: &syn::Expr,
    model_ident: &syn::Ident,
    fields: &FilterFields,
) -> syn::Result<LoweredFilter> {
    match expr {
        syn::Expr::Paren(paren) => lower_filter(&paren.expr, model_ident, fields),
        syn::Expr::Group(group) => lower_filter(&group.expr, model_ident, fields),
        syn::Expr::Path(_) => lower_filter_bool(expr, false, model_ident, fields),
        syn::Expr::Unary(syn::ExprUnary {
            op: syn::UnOp::Not(_),
            expr: inner,
            ..
        }) => lower_filter_bool(inner, true, model_ident, fields),
        syn::Expr::MethodCall(call) => lower_filter_probe(call, model_ident, fields),
        syn::Expr::Binary(binary) if matches!(binary.op, syn::BinOp::And(_)) => {
            let left = lower_filter(&binary.left, model_ident, fields)?;
            let right = lower_filter(&binary.right, model_ident, fields)?;
            let (left_rust, right_rust) = (&left.rust, &right.rust);
            Ok(LoweredFilter {
                rust: quote! { (#left_rust) && (#right_rust) },
                sql: format!("({}) AND ({})", left.sql, right.sql),
            })
        }
        syn::Expr::Binary(binary) => lower_filter_comparison(binary, model_ident, fields),
        other => Err(filter_grammar_error(other)),
    }
}
