//! Render the index columns and the show page properties.

use std::collections::BTreeMap;

use autumn_web::config::DatabaseBackend;

use crate::generate::dsl::{Field, FieldKind};
use crate::generate::scaffold_i18n;

use super::views::{ReferenceDisplay, cell_value_expr};

/// Whether a column of this kind is server-sortable via the generated
/// `list()` method (#1126).
///
/// Mirrors the orderable-type allowlist in the `#[model]` macro: every scalar
/// column is sortable EXCEPT binary blobs (`Bytea`/`Attachment`), closed-set
/// `Enum` columns (whose Rust type is a generated enum the macro doesn't emit a
/// sort arm for), and `Json` columns (`serde_json::Value` isn't in the macro's
/// orderable allowlist either — issue #1341). Emitting `.sortable(..)` only for
/// these keeps the rendered header links symmetric with what the server
/// actually applies — a link that resolves to the default order would be a
/// dead affordance.
pub(super) const fn kind_is_sortable(kind: FieldKind) -> bool {
    !matches!(
        kind,
        FieldKind::Bytea | FieldKind::Attachment | FieldKind::Enum | FieldKind::Json
    )
}

/// Whether this *field* should render a sortable index header.
///
/// [`kind_is_sortable`] answers the question for the column's storage type; an
/// at-rest encrypted column (issue #1340) fails it for a second reason the kind
/// cannot see. `#[encrypted]` columns are `String`, so the `#[model]` macro
/// happily puts them in its `ORDER BY` allowlist — but the database only holds
/// base64 ciphertext, so the server would order by envelope bytes. For a
/// randomized column that order is arbitrary and reshuffles on every write; for
/// a deterministic one it is stable but still unrelated to the plaintext order
/// the header link promises. Either way the control lies about what it does, so
/// don't render it (same posture as the nested child list, which withholds
/// `.sortable(..)` rather than stamp an `aria-sort` that never changes).
/// A `decimal` column is the third case, and only on `SQLite` (issue #1924):
/// the column is `TEXT` there, so `ORDER BY` compares strings — `"9"` after
/// `"10"`. The `#[model]` macro leaves such a column out of its sort allowlist
/// for that reason, so the header link would be dead *and* stamp an `aria-sort`
/// that never matches the rows. Withhold it, exactly as for an encrypted column.
pub(super) const fn field_is_sortable(field: &Field, backend: DatabaseBackend) -> bool {
    if matches!(backend, DatabaseBackend::Sqlite) && field.kind.is_decimal() {
        return false;
    }
    kind_is_sortable(field.kind) && !field.is_encrypted()
}

/// Emit the `let columns: Vec<Column<Pascal>> = vec![…];` block for the index handler.
///
/// Includes an "Id" column, one column per scaffold field (title-cased header),
/// and a trailing "Show" actions column. Scalar columns are marked `.sortable(..)`
/// (the sort key is the column's snake name) so the `data_table` renders header
/// links that the generated `list()` method applies against the model's column
/// allowlist (#1126). The trailing "Show" action column is never sortable.
#[allow(
    clippy::too_many_arguments,
    reason = "one column-vec renderer serving the index, the search fragment, the \
              trash table, and the nested child list — splitting it would fork the \
              header/cell emission the four surfaces must agree on"
)]
pub(super) fn render_columns_vec(
    // Decides whether a `decimal` column may advertise a sortable header (#1924).
    backend: DatabaseBackend,
    pascal_name: &str,
    snake_name: &str,
    fields: &[Field],
    reference_displays: &BTreeMap<String, ReferenceDisplay>,
    use_label_maps: bool,
    route_key_field: Option<&str>,
    // `true` for the flat index, which honours `?sort=&dir=`. `false` for the nested child list
    // (#1323): its order is a fixed `ORDER BY id DESC`, so a sortable header would be a dead
    // link with an `aria-sort` that never changes.
    sortable: bool,
    // With `--i18n` (#1349) each header is a `let`-bound `t!` lookup emitted first:
    // `Column::new` borrows it, so a `&t!(…)` temporary inside `vec![…]` would drop too early.
    labels: &scaffold_i18n::ViewLabels,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(fields.len() * 150 + 300);
    if labels.enabled() {
        let _ = writeln!(
            out,
            "    let l_col_id = {};",
            labels.lit("common.field.id", "Id")
        );
        for f in fields {
            let name = &f.name;
            let _ = writeln!(
                out,
                "    let l_col_{name} = {};",
                labels.lit(&format!("{snake_name}.field.{name}"), &title_case(name))
            );
        }
    }
    let _ = writeln!(
        out,
        "    let columns: Vec<autumn_web::widgets::Column<{pascal_name}>> = vec!["
    );
    let id_sortable = if sortable { ".sortable(\"id\")" } else { "" };
    let id_header = if labels.enabled() {
        "&l_col_id".to_owned()
    } else {
        format!("\"{}\"", title_case("id"))
    };
    let _ = writeln!(
        out,
        "        autumn_web::widgets::Column::new({id_header}, |row: &{pascal_name}| maud::html! {{ (row.id) }}){id_sortable},"
    );
    for f in fields {
        let header = if labels.enabled() {
            format!("&l_col_{}", f.name)
        } else {
            format!("\"{}\"", title_case(&f.name))
        };
        let sortable_suffix = if sortable && field_is_sortable(f, backend) {
            format!(".sortable(\"{}\")", f.name)
        } else {
            String::new()
        };
        // A displayable reference renders the parent's label from the handler's `{name}_labels`
        // map (#1146), not the raw id.
        let cell_expr = if use_label_maps
            && f.kind.is_reference()
            && reference_displays.contains_key(&f.name)
        {
            let name = &f.name;
            if f.nullable {
                format!(
                    "match &row.{name} {{ Some(v) => {name}_labels.get(&v.to_string()).map(String::as_str).unwrap_or(\"—\"), None => \"—\" }}"
                )
            } else {
                format!(
                    "{name}_labels.get(&row.{name}.to_string()).map(String::as_str).unwrap_or(\"—\")"
                )
            }
        } else {
            cell_value_expr(f)
        };
        // An encrypted column shows a redaction marker in list cells (#1340): a list discloses
        // every row's secret at once. The show view and edit form still render the real value,
        // as the admin's `.encrypted()` / `.encrypted_visible()` split does. `_row` because the
        // cell ignores it.
        let (binding, cell_expr) = if f.is_encrypted() {
            ("_row", "\"••••••••\"".to_owned())
        } else {
            ("row", cell_expr)
        };
        let _ = writeln!(
            out,
            "        autumn_web::widgets::Column::new({header}, |{binding}: &{pascal_name}| maud::html! {{ ({cell_expr}) }}){sortable_suffix},"
        );
    }
    // Show link column, keyed off the slug when the model has one (#1260), matching
    // `paths::show`'s `Path<String>` route.
    let show_link_arg =
        route_key_field.map_or_else(|| "row.id".to_owned(), |field| format!("&row.{field}"));
    let _ = writeln!(
        out,
        "        autumn_web::widgets::Column::new(\"\", |row: &{pascal_name}| maud::html! {{ (autumn_web::a11y::Link::new(paths::show({show_link_arg}), {})) }}),",
        labels.lit("common.show", "Show")
    );
    let _ = writeln!(out, "    ];");
    out
}

/// Emit the `vec![…]` body for the `props` binding in the `show` handler.
///
/// Produces one `("Label", maud::html! { value_expr })` tuple per row:
/// `id`, every DSL-declared field (humanized label), then `created_at`. A
/// `references` field with a resolved display (issue #1146) renders the
/// pre-loaded `{name}_label` variable (the parent's display value) instead of
/// the raw foreign-key id — see [`render_show_reference_label_loads`].
pub(super) fn render_show_property_rows(
    fields: &[Field],
    reference_displays: &BTreeMap<String, ReferenceDisplay>,
    // With `--i18n` (#1349) a label is a `let` binding (see `render_show_property_label_binds`):
    // `property_list` borrows `&str`, so an inline `t!` `String` would drop with the `vec![…]`.
    labels: &scaffold_i18n::ViewLabels,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(fields.len() * 100 + 150);
    let id_label = if labels.enabled() {
        "&l_prop_id".to_owned()
    } else {
        "\"Id\"".to_owned()
    };
    let _ = writeln!(out, "        ({id_label}, maud::html! {{ (row.id) }}),");
    for f in fields {
        // One key per field, shared with the index header and the form control, so the English
        // is Title Case like theirs.
        let label = if labels.enabled() {
            format!("&l_prop_{}", f.name)
        } else {
            format!("\"{}\"", humanize(&f.name))
        };
        let cell_expr = if f.kind.is_reference() && reference_displays.contains_key(&f.name) {
            format!("{}_label", f.name)
        } else if f.kind.is_attachment() {
            // A download link through the signed URL the handler resolved into `{name}_url`
            // (#1236), not the index's presence marker.
            let name = &f.name;
            // Matches `attachment_link`'s `--i18n` signature: the meta span it renders is bundle
            // text.
            let locale_arg = if labels.enabled() { "&locale, " } else { "" };
            format!(
                "attachment_link({locale_arg}row.{name}.as_ref(), {name}_url.as_deref(), \"{name}\")"
            )
        } else if f.kind.is_rich_text() {
            // The Markdown source is user-submitted, so it renders through `render_user_content`
            // (raw HTML off, output sanitized) (#1255). This is the scaffold's only pre-escaped
            // markup from a user-controlled column.
            let name = &f.name;
            if f.nullable {
                format!(
                    "autumn_web::markdown::render_user_content(row.{name}.as_deref().unwrap_or_default())"
                )
            } else {
                format!("autumn_web::markdown::render_user_content(&row.{name})")
            }
        } else {
            cell_value_expr(f)
        };
        out.push_str("        (");
        out.push_str(&label);
        out.push_str(", maud::html! { (");
        out.push_str(&cell_expr);
        out.push_str(") }),\n");
    }
    let created_label = if labels.enabled() {
        "&l_prop_created_at".to_owned()
    } else {
        "\"Created at\"".to_owned()
    };
    let _ = writeln!(
        out,
        "        ({created_label}, maud::html! {{ (row.created_at.to_string()) }}),"
    );
    out
}

/// The `let l_prop_* = t!(…);` bindings the `show` view evaluates before
/// building its `props` vec (issue #1349).
///
/// Separate from [`render_show_property_rows`] because `property_list` borrows
/// each label for the life of the slice: a `t!` call spliced straight into the
/// `vec![…]` would produce a `String` temporary dropped at the end of that
/// statement. Empty without `--i18n`, where the labels are `&'static str`
/// literals with nothing to bind.
pub(super) fn render_show_property_label_binds(
    fields: &[Field],
    snake_name: &str,
    labels: &scaffold_i18n::ViewLabels,
) -> String {
    use std::fmt::Write as _;
    if !labels.enabled() {
        return String::new();
    }
    let mut out = String::with_capacity(fields.len() * 60 + 120);
    let _ = writeln!(
        out,
        "    let l_prop_id = {};",
        labels.lit("common.field.id", "Id")
    );
    for f in fields {
        let name = &f.name;
        let _ = writeln!(
            out,
            "    let l_prop_{name} = {};",
            labels.lit(&format!("{snake_name}.field.{name}"), &title_case(name))
        );
    }
    let _ = writeln!(
        out,
        "    let l_prop_created_at = {};",
        labels.lit("common.field.created_at", &title_case("created_at"))
    );
    out
}

/// Emit the `let l_tr_… = …;` bindings `show_view` hands to
/// `TransitionLabels`, one group label per state-machine column plus one button
/// label per DISTINCT target state (issue #2227). Empty without `--i18n`.
///
/// Per distinct target state, not per edge. Two edges that end at the same
/// state share one button. A key per edge would define a translation the view
/// never reads.
///
/// The keys are per model, per field, and per state, unlike the rich-text
/// chrome. A state token such as `published` reads differently beside each
/// column it belongs to, so one shared key could not serve them all.
///
/// The button labels are built in `l_tr_{field}_texts`, and
/// `l_tr_{field}_buttons` borrows from it. `TransitionLabels` borrows too, so
/// a `t!(locale, …)` temporary built directly in the array would drop before
/// the view uses it.
pub(super) fn render_show_transition_label_binds(
    sm_fields: &[&Field],
    snake_name: &str,
    labels: &scaffold_i18n::ViewLabels,
) -> String {
    use std::fmt::Write as _;
    if !labels.enabled() {
        return String::new();
    }
    let mut out = String::new();
    for f in sm_fields {
        let field = &f.name;
        let Some(sm) = f.state_machine.as_ref() else {
            continue;
        };
        let mut targets: Vec<&str> = Vec::new();
        for edge in &sm.transitions {
            if !targets.contains(&edge.to.as_str()) {
                targets.push(edge.to.as_str());
            }
        }
        let _ = writeln!(
            out,
            "    let l_tr_{field}_group = {};",
            labels.lit(
                &format!("{snake_name}.field.{field}.transitions"),
                &format!("{field} transitions")
            )
        );
        let mut texts = String::new();
        let mut buttons = String::new();
        for (index, to) in targets.iter().enumerate() {
            let _ = write!(
                texts,
                "\n        {},",
                labels.lit(
                    &format!("{snake_name}.field.{field}.transition.{to}"),
                    &format!("Mark as {to}")
                )
            );
            let _ = write!(
                buttons,
                "\n        (\"{to}\", l_tr_{field}_texts[{index}].as_str()),"
            );
        }
        let _ = writeln!(out, "    let l_tr_{field}_texts = [{texts}\n    ];");
        let _ = writeln!(out, "    let l_tr_{field}_buttons = [{buttons}\n    ];");
        let _ = writeln!(
            out,
            "    let l_tr_{field}_labels = autumn_web::widgets::TransitionLabels::new()\n        \
             .group(&l_tr_{field}_group)\n        \
             .buttons(&l_tr_{field}_buttons);"
        );
    }
    out
}

/// Emit the `let {name}_label: String = …;` bindings the `show` handler
/// evaluates before building its `props`, one per `references` field with a
/// resolved display column (issue #1146). Each does a single per-view lookup
/// of the parent's display value (the batched variant is out of scope, #835),
/// falling back to the id string if the parent row (or its display value) is
/// missing. Empty when the resource has no displayable references.
pub(super) fn render_show_reference_label_loads(
    fields: &[Field],
    reference_displays: &BTreeMap<String, ReferenceDisplay>,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for f in fields {
        let Some(display) = reference_displays.get(&f.name) else {
            continue;
        };
        let Some(table) = f.reference_table() else {
            continue;
        };
        let name = &f.name;
        let column = &display.column;
        // Both forms fall back to the id on a miss, so the show page never renders a blank for a
        // real FK.
        let found_expr = if display.column_nullable {
            format!(
                "{table}::table.find(fk).select({table}::{column}).first::<Option<String>>(&mut *db).await.ok().flatten().unwrap_or_else(|| fk.to_string())"
            )
        } else {
            format!(
                "{table}::table.find(fk).select({table}::{column}).first::<String>(&mut *db).await.unwrap_or_else(|_| fk.to_string())"
            )
        };
        if f.nullable {
            let _ = writeln!(
                out,
                "    let {name}_label: String = match row.{name} {{ Some(fk) => {found_expr}, None => \"—\".to_string() }};"
            );
        } else {
            let _ = writeln!(
                out,
                "    let {name}_label: String = {{ let fk = row.{name}; {found_expr} }};"
            );
        }
    }
    out
}

/// Emit the `let {name}_labels: HashMap<String, String> = …;` bindings the
/// plain (non-sharded) `index` handler evaluates before building its data-table
/// columns, one per `references` field with a resolved display column
/// (issue #1146, batched per #835). Unlike the in-FORM `<select>`, which
/// needs every possible parent row, the index only ever displays the parent
/// label for the page's own rows — so this queries just the FK ids present
/// in `page_data.content` (`WHERE id = ANY(...)`, at most one page's worth of
/// ids) instead of reusing the form's `{name}_select_options` loader, which
/// scans the WHOLE referenced table on every index view regardless of page
/// size. Empty when the resource has no displayable references.
pub(super) fn render_index_reference_label_loads(
    reference_fields: &[&Field],
    reference_displays: &BTreeMap<String, ReferenceDisplay>,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for f in reference_fields {
        let Some(display) = reference_displays.get(&f.name) else {
            continue;
        };
        let Some(table) = f.reference_table() else {
            continue;
        };
        let name = &f.name;
        let column = &display.column;
        let (load_ty, label_expr) = if display.column_nullable {
            ("Option<String>", "label.unwrap_or_else(|| id.to_string())")
        } else {
            ("String", "label")
        };
        let ids_expr = if f.nullable {
            format!("page_data.content.iter().filter_map(|row| row.{name}).collect()")
        } else {
            format!("page_data.content.iter().map(|row| row.{name}).collect()")
        };
        let _ = writeln!(
            out,
            "    let {name}_ids: Vec<i64> = {ids_expr};\n    \
             let {name}_labels: std::collections::HashMap<String, String> = {table}::table\n        \
             .filter({table}::id.eq_any({name}_ids))\n        \
             .select(({table}::id, {table}::{column}))\n        \
             .load::<(i64, {load_ty})>(&mut *db)\n        \
             .await?\n        \
             .into_iter()\n        \
             .map(|(id, label)| (id.to_string(), {label_expr}))\n        \
             .collect();"
        );
    }
    out
}

/// Humanize a `snake_case` field name: capitalize only the first word.
///
/// `created_at` → `"Created at"`, `user_name` → `"User name"`.
/// Matches the humanization convention used in Phoenix / Rails form labels.
pub(super) fn humanize(s: &str) -> String {
    let replaced = s.replace('_', " ");
    let mut chars = replaced.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_uppercase().to_string() + chars.as_str()
    })
}

/// Convert `snake_case` field name to `Title Case` header label.
pub(super) fn title_case(s: &str) -> String {
    s.split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_uppercase().to_string() + chars.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The error code the `validator` crate reports for one `#[validate(…)]` rule,
/// or `None` when the rule carries its own `message` (issue #2227).
///
/// The code is the rule's own name — the token before any `(`. So `email` gives
/// `email` and `length(min = 5)` gives `length`, which is what `e.code` holds at
/// runtime.
///
/// A rule with an explicit `message` never reaches the resolver: autumn-web
/// keeps that message. An arm for it would define a key nothing ever reads, and
/// a translator would work on text the app never shows.
pub(super) fn validator_code_for_rule(rule: &str) -> Option<&str> {
    if rule.replace(' ', "").contains("message=") {
        return None;
    }
    let code = rule.split('(').next().unwrap_or(rule).trim();
    (!code.is_empty()).then_some(code)
}
