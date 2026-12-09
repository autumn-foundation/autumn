//! Association declarations and their parsing.

use quote::format_ident;
use syn::LitStr;

use autumn_macros_support::naming::{infer_table_name, pascal_to_snake, pluralize_word};

use super::association_emit::check_m2m_mutation_name_collisions;

/// The three declarative association kinds supported on `#[model]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum AssocKind {
    /// `#[belongs_to(Target, fk = ...)]` — the foreign key lives on *this*
    /// model and points at the target's primary key.
    BelongsTo,
    /// `#[has_many(Target, fk = ...)]` — the foreign key lives on the *target*
    /// and points back at this model's primary key.
    HasMany,
    /// `#[has_one(Target, fk = ...)]` — like `has_many`, but at most one
    /// related record.
    HasOne,
}

/// The `dependent = <action>` / `on_delete = <action>` cascade action declared
/// on a model `#[has_many]` / `#[has_one]` association (#1738). Mirrors the
/// repository-attribute `on_delete` actions one-for-one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DependentAction {
    Destroy,
    DeleteAll,
    Nullify,
    Restrict,
}

impl DependentAction {
    /// Parse the spelling accepted after `dependent =` / `on_delete =`. Returns
    /// `None` for an unknown action so the caller can emit a directed error.
    fn parse(action: &str) -> Option<Self> {
        match action {
            "destroy" => Some(Self::Destroy),
            "delete_all" => Some(Self::DeleteAll),
            "nullify" => Some(Self::Nullify),
            "restrict" => Some(Self::Restrict),
            _ => None,
        }
    }

    /// The `::autumn_web::repository::DependentAction` variant token.
    pub(super) fn variant_ident(self) -> proc_macro2::Ident {
        let name = match self {
            Self::Destroy => "Destroy",
            Self::DeleteAll => "DeleteAll",
            Self::Nullify => "Nullify",
            Self::Restrict => "Restrict",
        };
        format_ident!("{name}")
    }
}

/// A resolved `counter_cache` declaration on a `#[belongs_to]` (#1325).
///
/// `#[belongs_to(Post, counter_cache)]` is the bare flag; `counter_cache =
/// "comment_count"` names the parent column explicitly.
#[derive(Clone, Debug)]
pub(super) struct CounterCacheDecl {
    /// The explicitly named counter column, when given. `None` means the
    /// convention applies: `{snake(ChildModel)}_count`.
    ///
    /// The convention is deliberately **singular** (`comment_count`, not Rails'
    /// `comments_count`): it matches `#[votable(aggregate = count)]`'s
    /// `{name}_count` and the `posts.comment_count` /
    /// `subreddits.subscriber_count` columns autumn's own examples have shipped
    /// since their first migration.
    column: Option<String>,
    /// The parent's tenant-discriminator column, from
    /// `counter_cache_tenant = "<column>"`.
    ///
    /// Explicit rather than inferred: a counter update writes a parent row the
    /// caller only had to name the id of, so on a shared multi-tenant table it
    /// must be confined to the caller's tenant — but `#[model]` on the *child*
    /// cannot see the parent's fields, and guessing `tenant_id` would break
    /// every app whose tenant-scoped child hangs off a global parent with a hard
    /// `column does not exist` error. Naming it is the author asserting the
    /// parent really has it.
    pub(super) tenant_column: Option<String>,
    /// The parent's physical primary-key column, from
    /// `parent_pk = "<column>"` (#2662).
    ///
    /// Explicit rather than inferred, for the same visibility reason as
    /// `tenant_column`: `#[model]` on the *child* cannot see the parent's
    /// `#[id]` field or its `#[diesel(column_name)]`, and the maintenance SQL
    /// interpolates this column straight into `WHERE <parent>.<parent_pk> =
    /// ...` — a wrong guess would be a runtime SQL error, not a compile error.
    /// `None` keeps the `"id"` default. Naming it is the author asserting the
    /// parent really is keyed by it.
    pub(super) parent_pk: Option<String>,
    /// Span of the `counter_cache` key, for diagnostics raised after parsing.
    pub(super) span: proc_macro2::Span,
}

/// A resolved association declaration: kind, target model, the (possibly
/// inferred) foreign-key column, and the accessor/store name.
pub(super) struct Association {
    pub(super) kind: AssocKind,
    pub(super) target: syn::Ident,
    /// The foreign-key column name. For `belongs_to` it is a column on this
    /// model; for `has_many`/`has_one` it is a column on the target. For a
    /// `through =` (many-to-many) `has_many`, this is the join table's
    /// column pointing back at *this* model (e.g. `post_id`).
    pub(super) fk: String,
    /// The accessor method name and association store key, e.g. `author`,
    /// `comments`, `subreddit`.
    pub(super) name: String,
    /// Set for a many-to-many `has_many(Target, through = join_table)`
    /// association: the join table this association is preloaded/mutated
    /// through, plus the join table's column pointing at the target model.
    pub(super) through: Option<ThroughSpec>,
    /// The `dependent = <action>` / `on_delete = <action>` cascade action, when
    /// declared on a `#[has_many]` / `#[has_one]` (#1738). Drives the runtime
    /// [`AutumnDependents`] impl `#[model]` emits so the parent repository's
    /// `delete_by_id` cascades this association without a repository-attribute
    /// `dependent(…)`.
    pub(super) dependent: Option<DependentAction>,
    /// Explicit override for the singular used to derive the many-to-many
    /// `add_`/`remove_` mutation helper names (`helper = "follower"` →
    /// `add_follower`/`remove_follower`). When absent, the singular is derived
    /// from the target type name. Distinct overrides let a model declare two
    /// m2m associations to the *same* target type (e.g. `followers` and
    /// `following`, both through `Friendship` to `User`) without their
    /// target-derived helpers colliding.
    pub(super) helper: Option<String>,
    /// The `counter_cache` declaration on a `#[belongs_to]` (#1325). Drives the
    /// runtime [`AutumnCounterCaches`] impl `#[model]` emits, which the child's
    /// generated repository consults to keep `{parent}.{child}_count` current.
    pub(super) counter_cache: Option<CounterCacheDecl>,
    /// `references = "<column>"` on a `#[belongs_to]` (#3033): the parent
    /// column the foreign key stores. `None` means `"id"`. The preload loader,
    /// counter cache and derivations on this leg all use it.
    pub(super) references: Option<String>,
}

/// The join-table half of a many-to-many `has_many(..., through = ...)`
/// association.
pub(super) struct ThroughSpec {
    /// The join table name, e.g. `post_tags`.
    pub(super) table: String,
    /// The join table's column pointing at the target model, e.g. `tag_id`.
    pub(super) target_fk: String,
}

/// Resolve the foreign-key column and accessor name for an association,
/// applying autumn's conventions when the `fk` is not given explicitly.
///
/// * `belongs_to(User)` on `Post` → fk `user_id`, name `user`.
/// * `belongs_to(User, fk = author_id)` on `Post` → fk `author_id`, name `author`.
/// * `has_many(Comment)` on `Post` → fk `post_id` (on `Comment`), name `comments`.
/// * `has_one(Profile)` on `User` → fk `user_id` (on `Profile`), name `profile`.
pub(super) fn resolve_fk_and_name(
    kind: AssocKind,
    model_ident: &syn::Ident,
    target_ident: &syn::Ident,
    explicit_fk: Option<&str>,
) -> (String, String) {
    let snake_target = pascal_to_snake(&target_ident.to_string());
    let snake_source = pascal_to_snake(&model_ident.to_string());
    match kind {
        AssocKind::BelongsTo => {
            let fk = explicit_fk.map_or_else(|| format!("{snake_target}_id"), ToOwned::to_owned);
            let name = fk.strip_suffix("_id").unwrap_or(&fk).to_owned();
            (fk, name)
        }
        AssocKind::HasMany => {
            let fk = explicit_fk.map_or_else(|| format!("{snake_source}_id"), ToOwned::to_owned);
            let name = pluralize_word(&snake_target);
            (fk, name)
        }
        AssocKind::HasOne => {
            let fk = explicit_fk.map_or_else(|| format!("{snake_source}_id"), ToOwned::to_owned);
            (fk, snake_target)
        }
    }
}

/// Parse a single association attribute body, e.g.
/// `User, fk = author_id` or `Post, fk = author_id, name = authored_posts`.
///
/// `name = …` overrides the derived accessor/store name, so multiple
/// associations can target the same model without colliding (e.g.
/// `#[has_many(Post, fk = author_id, name = authored)]` plus
/// `#[has_many(Post, fk = approver_id, name = approved)]`).
/// Resolve a `dependent = <action>` / `on_delete = <action>` key on a model
/// association attribute into a validated [`DependentAction`], or a directed
/// error (#1738).
///
/// On `#[has_many]` / `#[has_one]` the spelling is now wired: `#[model]` emits a
/// runtime [`AutumnDependents`] impl so the parent repository's `delete_by_id`
/// cascades this association (resolving the child repository via the
/// `Pg{Child}Repository` naming convention) — the same transactional cascade
/// the repository-attribute `dependent(PgChildRepository, …)` form produces. An
/// unknown action is still rejected. On `#[belongs_to]` the key remains an
/// error: the child foreign key lives on that side, so there is no dependent to
/// cascade.
pub(super) fn parse_dependent_action(
    kind: AssocKind,
    key: &syn::Ident,
    action: &str,
) -> syn::Result<DependentAction> {
    if kind == AssocKind::BelongsTo {
        return Err(syn::Error::new_spanned(
            key,
            "`dependent`/`on_delete` is not valid on `#[belongs_to]`: the child \
             foreign key lives on this (belongs_to) side, so there is no \
             dependent to cascade — declare the cascade on the parent's \
             `#[has_many]`/`#[has_one]` instead",
        ));
    }
    DependentAction::parse(action).ok_or_else(|| {
        syn::Error::new_spanned(
            key,
            format!(
                "unknown dependent action `{action}`; expected one of \
                 `destroy`, `delete_all`, `nullify`, `restrict`"
            ),
        )
    })
}

// Accumulates per-feature parsing/validation for each association key (`fk`,
// `name`, `through`, `target_fk`, `dependent`/`on_delete`, `helper`), so it
// grows past the line lint as association options are added.
#[allow(clippy::too_many_lines)]
pub(super) fn parse_assoc_attr(
    attr: &syn::Attribute,
    kind: AssocKind,
    model_ident: &syn::Ident,
) -> syn::Result<Association> {
    use syn::parse::ParseStream;

    let (
        target,
        explicit_fk,
        explicit_name,
        explicit_through,
        explicit_target_fk,
        dependent,
        explicit_helper,
        counter_cache,
        counter_cache_tenant,
        parent_pk,
        references,
    ) = attr.parse_args_with(|input: ParseStream| {
        let target: syn::Ident = input.parse()?;
        let mut explicit_fk: Option<String> = None;
        let mut explicit_name: Option<String> = None;
        let mut explicit_through: Option<String> = None;
        let mut explicit_target_fk: Option<String> = None;
        // The key's span rides along so a later cross-key rejection (the
        // `through =` combination below) can point its caret at the offending
        // `dependent`/`on_delete` key — the thing the fix removes — rather than
        // at the association's target ident.
        let mut dependent: Option<(DependentAction, proc_macro2::Span)> = None;
        let mut explicit_helper: Option<String> = None;
        let mut counter_cache: Option<CounterCacheDecl> = None;
        let mut counter_cache_tenant: Option<(String, proc_macro2::Span)> = None;
        // `parent_pk` rides along with its span like `counter_cache_tenant`:
        // a later cross-key rejection points its caret at the offending key.
        let mut parent_pk: Option<(String, proc_macro2::Span)> = None;
        let mut references: Option<String> = None;
        // Zero or more trailing `, key = value` pairs (`fk`, `name`,
        // `through`, `target_fk`, `helper`), any order — plus `counter_cache`,
        // the one key that is also legal as a bare flag.
        while input.peek(syn::Token![,]) {
            input.parse::<syn::Token![,]>()?;
            let key: syn::Ident = input.parse()?;
            // `counter_cache` may appear bare (`#[belongs_to(Post,
            // counter_cache)]`) or with an explicit column
            // (`counter_cache = "comment_count"`), so its `=` is optional.
            if key == "counter_cache" && !input.peek(syn::Token![=]) {
                counter_cache = Some(CounterCacheDecl {
                    column: None,
                    tenant_column: None,
                    parent_pk: None,
                    span: key.span(),
                });
                continue;
            }
            input.parse::<syn::Token![=]>()?;
            // Accept either a bare identifier (`fk = author_id`) or a string
            // literal (`fk = "author_id"`).
            let value = if input.peek(LitStr) {
                input.parse::<LitStr>()?.value()
            } else {
                input.parse::<syn::Ident>()?.to_string()
            };
            if key == "counter_cache" {
                check_column_ident(&key, "counter_cache", &value)?;
                counter_cache = Some(CounterCacheDecl {
                    column: Some(value),
                    tenant_column: None,
                    parent_pk: None,
                    span: key.span(),
                });
            } else if key == "counter_cache_tenant" {
                check_column_ident(&key, "counter_cache", &value)?;
                counter_cache_tenant = Some((value, key.span()));
            } else if key == "parent_pk" {
                // The parent's physical primary-key column: only meaningful
                // alongside `counter_cache`, which is the only maintenance
                // that addresses the parent by key.
                check_column_ident(&key, "parent_pk", &value)?;
                parent_pk = Some((value, key.span()));
            } else if key == "references" {
                if kind != AssocKind::BelongsTo {
                    return Err(syn::Error::new_spanned(
                        &key,
                        "`references = <column>` names the parent key a \
                         foreign key stores, so it is only valid on `belongs_to`",
                    ));
                }
                check_column_ident(&key, "references", &value)?;
                references = Some(value);
            } else if key == "fk" {
                explicit_fk = Some(value);
            } else if key == "name" {
                explicit_name = Some(value);
            } else if key == "through" {
                explicit_through = Some(value);
            } else if key == "target_fk" {
                explicit_target_fk = Some(value);
            } else if key == "helper" {
                explicit_helper = Some(value);
            } else if key == "dependent" || key == "on_delete" {
                dependent = Some((parse_dependent_action(kind, &key, &value)?, key.span()));
            } else {
                return Err(syn::Error::new_spanned(
                    &key,
                    "expected `fk = <column>`, `name = <accessor>`, \
                         `through = <join_table>`, `target_fk = <column>`, \
                         `helper = <singular>`, `counter_cache` / \
                         `counter_cache = <column>`, \
                         `counter_cache_tenant = <column>`, \
                         `parent_pk = <column>`, or `references = <column>` \
                         in association attribute",
                ));
            }
        }
        Ok((
            target,
            explicit_fk,
            explicit_name,
            explicit_through,
            explicit_target_fk,
            dependent,
            explicit_helper,
            counter_cache,
            counter_cache_tenant,
            parent_pk,
            references,
        ))
    })?;

    // `counter_cache_tenant` scopes the counter cache; on its own it means
    // nothing, and silently ignoring it would leave a multi-tenant app believing
    // it was protected. `parent_pk` names the key the maintenance addresses the
    // parent by; without a counter cache to maintain there is nothing to
    // address.
    let counter_cache = match (counter_cache, counter_cache_tenant, parent_pk) {
        (Some(decl), Some((tenant_column, _)), parent_pk) => Some(CounterCacheDecl {
            tenant_column: Some(tenant_column),
            parent_pk: parent_pk.map(|(parent_pk, _)| parent_pk),
            ..decl
        }),
        (Some(decl), None, parent_pk) => Some(CounterCacheDecl {
            parent_pk: parent_pk.map(|(parent_pk, _)| parent_pk),
            ..decl
        }),
        (None, Some((_, span)), _) => {
            return Err(syn::Error::new(
                span,
                "`counter_cache_tenant = \"<column>\"` scopes a counter cache to \
                 the caller's tenant, so it requires `counter_cache` on the same \
                 association",
            ));
        }
        (None, None, Some((_, span))) => {
            return Err(syn::Error::new(
                span,
                "`parent_pk = \"<column>\"` names the parent primary-key column \
                 the counter maintenance addresses, so it requires \
                 `counter_cache` on the same association",
            ));
        }
        (None, None, None) => None,
    };

    // `references` is the one source of truth for the parent key: a counter
    // cache inherits it, and a conflicting `parent_pk` is rejected.
    let counter_cache = match (counter_cache, references.as_deref()) {
        (Some(decl), Some(refs)) => match decl.parent_pk.as_deref() {
            Some(pk) if pk != refs => {
                return Err(syn::Error::new(
                    decl.span,
                    format!(
                        "`parent_pk = \"{pk}\"` conflicts with `references = \
                         \"{refs}\"` on the same association: name the key once"
                    ),
                ));
            }
            _ => Some(CounterCacheDecl {
                parent_pk: Some(refs.to_owned()),
                ..decl
            }),
        },
        (decl, _) => decl,
    };

    if let Some(decl) = counter_cache.as_ref()
        && kind != AssocKind::BelongsTo
    {
        return Err(syn::Error::new(
            decl.span,
            format!(
                "`counter_cache` is a `#[belongs_to]` option: the counter is \
                 maintained by the child's repository — the side that owns the \
                 foreign key and runs the insert/delete — so there is nothing on \
                 this side to hang the maintenance off. Move it to the child \
                 model's `#[belongs_to(...)]`, i.e. `#[belongs_to({model_ident}, \
                 counter_cache)]` on `{target}`"
            ),
        ));
    }
    if let Some(decl) = counter_cache.as_ref()
        && explicit_through.is_some()
    {
        return Err(syn::Error::new(
            decl.span,
            "`counter_cache` is not supported on a `through = <join_table>` \
             (many-to-many) association: its foreign key names a column on the \
             join table, not on this model, so the generated increment would \
             read a column that does not exist. Counters over join tables are \
             out of scope — map the join table as its own model and put \
             `counter_cache` on its `#[belongs_to]`",
        ));
    }

    if explicit_through.is_some() && kind != AssocKind::HasMany {
        return Err(syn::Error::new_spanned(
            &target,
            "`through = <join_table>` (many-to-many) is only supported on \
             `has_many`, not `belongs_to`/`has_one`",
        ));
    }
    if explicit_target_fk.is_some() && explicit_through.is_none() {
        return Err(syn::Error::new_spanned(
            &target,
            "`target_fk = <column>` requires `through = <join_table>`",
        ));
    }
    if let Some((_, dependent_span)) = dependent.as_ref()
        && explicit_through.is_some()
    {
        // A `through = <join_table>` association's `fk` names a column on the
        // *join table*, not on the target model. The emitted cascade calls the
        // target repository's `__autumn_apply_dependent_on_conn`, whose SQL
        // treats `fk` as a column on the target table — so the cascade would
        // hit e.g. `tags.post_id` (nonexistent) instead of the join table.
        // Reject the combination directed rather than silently mis-cascading.
        // (Generating a real join-table cascade is a possible future
        // enhancement; a clean reject is the correct minimal behavior.)
        return Err(syn::Error::new(
            *dependent_span,
            "`dependent`/`on_delete` cascade is not supported on a `through = \
             <join_table>` (many-to-many) association: its foreign key names a \
             column on the join table, not on the target model, so the cascade \
             would delete/nullify the wrong rows — remove `dependent`/\
             `on_delete`, or declare the cascade on a model that maps the join \
             table directly",
        ));
    }
    if explicit_helper.is_some() && explicit_through.is_none() {
        return Err(syn::Error::new_spanned(
            &target,
            "`helper = <singular>` overrides the many-to-many `add_`/`remove_` \
             mutation-helper names and therefore requires `through = \
             <join_table>` (it has no effect on plain `belongs_to`/`has_one`/\
             non-`through` `has_many` associations)",
        ));
    }

    let (fk, derived_name) =
        resolve_fk_and_name(kind, model_ident, &target, explicit_fk.as_deref());
    let name = explicit_name.unwrap_or(derived_name);

    let through = explicit_through.map(|table| {
        let snake_target = pascal_to_snake(&target.to_string());
        let target_fk = explicit_target_fk.unwrap_or_else(|| format!("{snake_target}_id"));
        ThroughSpec { table, target_fk }
    });

    Ok(Association {
        kind,
        target,
        fk,
        name,
        through,
        dependent: dependent.map(|(action, _span)| action),
        helper: explicit_helper,
        // A counter cache's `parent_pk` names the same parent key, so the
        // loader reads one value whichever spelling the author chose.
        references: references.or_else(|| {
            counter_cache
                .as_ref()
                .and_then(|decl| decl.parent_pk.clone())
        }),
        counter_cache,
    })
}

/// The `T` of an `Option<T>`, for any spelling of the path (`Option<T>`,
/// `std::option::Option<T>`, `::core::option::Option<T>`).
pub(super) fn option_inner(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(type_path) = ty else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    if segment.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    args.args.iter().find_map(|arg| match arg {
        syn::GenericArgument::Type(inner) => Some(inner),
        _ => None,
    })
}

/// Reject a column-naming attribute value that is not a plain identifier.
///
/// The value is spliced verbatim into generated SQL — `UPDATE posts SET
/// <column> = <column> + $1 …` — so it is the one user-controlled name in the
/// counter-cache and derivation codegen that reaches `format!`. Rejecting it
/// here, spanned on the key, is what keeps that splice safe; the run-time
/// `is_plain_identifier` guard in `autumn_web::counter_cache` is the backstop.
///
/// `keyword` is the attribute key as the diagnostic should spell it
/// (`counter_cache`, `column`, `tenant`).
pub(super) fn check_column_ident(key: &syn::Ident, keyword: &str, value: &str) -> syn::Result<()> {
    let plain = !value.is_empty()
        && !value.starts_with(|c: char| c.is_ascii_digit())
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain {
        return Ok(());
    }
    Err(syn::Error::new_spanned(
        key,
        format!(
            "`{value}` is not a valid column name for `{keyword} = ...`: \
             the value is spliced verbatim into the generated `UPDATE <parent> \
             SET <column> = <column> + $1` statement, so it must be a plain \
             identifier — ASCII letters, digits and underscores only, and no \
             leading digit"
        ),
    ))
}

/// Collect all `#[belongs_to]` / `#[has_many]` / `#[has_one]` declarations from
/// a model's outer attributes, in source order.
pub(super) fn resolve_associations(
    model_ident: &syn::Ident,
    attrs: &[syn::Attribute],
) -> syn::Result<Vec<Association>> {
    let mut out = Vec::new();
    for attr in attrs {
        let kind = if attr.path().is_ident("belongs_to") {
            AssocKind::BelongsTo
        } else if attr.path().is_ident("has_many") {
            AssocKind::HasMany
        } else if attr.path().is_ident("has_one") {
            AssocKind::HasOne
        } else {
            continue;
        };
        out.push(parse_assoc_attr(attr, kind, model_ident)?);
    }
    check_m2m_mutation_name_collisions(&out)?;
    check_counter_cache_collisions(model_ident, &out)?;
    Ok(out)
}

/// The parent column a counter-cached association maintains: the explicit
/// `counter_cache = "..."` override, else `{snake(ChildModel)}_count`.
pub(super) fn counter_cache_column(
    model_ident: &syn::Ident,
    assoc: &Association,
) -> Option<String> {
    let decl = assoc.counter_cache.as_ref()?;
    Some(
        decl.column
            .clone()
            .unwrap_or_else(|| format!("{}_count", pascal_to_snake(&model_ident.to_string()))),
    )
}

/// Reject two counter-cached legs that resolve onto the **same**
/// `(parent table, counter column)` pair.
///
/// Both legs would move one column on every insert, double-counting silently
/// and permanently. This is not a hypothetical: the default column name is
/// derived from the *child* model, so two `belongs_to` legs to the same parent
/// type (`Message` → `sender` / `recipient`, both `User`) collide by default.
///
/// Legs to *different* parent tables that happen to share a column name are
/// fine — they are different columns on different tables — so the key is the
/// pair, not the name.
pub(super) fn check_counter_cache_collisions(
    model_ident: &syn::Ident,
    assocs: &[Association],
) -> syn::Result<()> {
    let mut seen: Vec<(String, String)> = Vec::new();
    for assoc in assocs {
        let Some(column) = counter_cache_column(model_ident, assoc) else {
            continue;
        };
        let parent_table = infer_table_name(&assoc.target);
        let key = (parent_table.clone(), column.clone());
        if seen.contains(&key) {
            let span = assoc
                .counter_cache
                .as_ref()
                .map_or_else(proc_macro2::Span::call_site, |d| d.span);
            return Err(syn::Error::new(
                span,
                format!(
                    "two counter-cached associations on `{model_ident}` both \
                     maintain `{parent_table}.{column}`, so every insert would \
                     count twice. The column name defaults to \
                     `{{snake(model)}}_count`, which collides whenever two \
                     `belongs_to` legs point at the same parent — give at least \
                     one of them an explicit `counter_cache = \"<column>\"` (and \
                     a matching column on `{parent_table}`)"
                ),
            ));
        }
        seen.push(key);
    }
    Ok(())
}
