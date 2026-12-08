//! Render the nested section, the form inputs and the HTML5 constraints.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use autumn_web::config::DatabaseBackend;

use crate::generate::dsl::{Field, FieldKind, StringWidget};
use crate::generate::naming::humanize_label;
use crate::generate::scaffold_i18n;
use crate::generate::schema_edit::unique_index_name;

use super::changeset::insert_record_expr;
use super::columns::render_columns_vec;

/// Render the `--belongs-to` nested surface appended to the child's routes
/// module (issue #1323): the shared `children_section` the parent's own `show`
/// view renders, the full-page `nested_view` wrapper, and the two nested
/// handlers (`GET`/`POST /<parents>/{<fk>}/<children>`).
///
/// Returns the empty string for every flat scaffold, so a resource generated
/// without `--belongs-to` keeps byte-for-byte the output it had before this
/// feature existed.
#[allow(
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    clippy::too_many_lines,
    reason = "one template — the whole point is a single place that prints one \
              coherent block of generated code"
)]
pub(super) fn render_nested_section(
    backend: DatabaseBackend,
    pascal_name: &str,
    snake_name: &str,
    plural: &str,
    nesting: &crate::generate::nested::Nesting,
    // The form field list, as the flat index and forms use.
    fields: &[Field],
    reference_fields: &[&Field],
    reference_displays: &BTreeMap<String, ReferenceDisplay>,
    route_key_field: Option<&str>,
    soft_delete: bool,
    has_state_machine: bool,
    has_lock_version: bool,
    has_unique: bool,
    authorize: bool,
    // The owner column the flat index scopes to (#1125/#1830). The nested list applies the same
    // scoping, so nesting never widens what a resource discloses.
    owner_scoped: Option<&str>,
    layout_fn: &str,
    cp_nested: &str,
    flash_arg: &str,
) -> String {
    let fk = nesting.fk.as_str();
    let parent_plural = nesting.parent_plural.as_str();
    let parent_pascal = nesting.parent_pascal.as_str();
    let parent_snake = nesting.parent_snake.as_str();
    let route = nesting.route_path(plural);

    // Drop the parent FK column: in a list scoped to one parent it is the same on every row (and
    // with display labels, #1146, would cost an extra query per page).
    let list_fields: Vec<Field> = fields.iter().filter(|f| f.name != fk).cloned().collect();

    // Display-label maps for the remaining `references` columns, loaded only for this page's FK
    // values (#835). Not `render_index_reference_label_loads`: this helper holds the connection
    // as `&mut Db` (so a parent can render several children off one connection), which needs a
    // `&mut **db` reborrow.
    let mut label_loads = String::new();
    for f in reference_fields {
        if f.name == fk {
            continue;
        }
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
            label_loads,
            "    let {name}_ids: Vec<i64> = {ids_expr};\n    \
             let {name}_labels: std::collections::HashMap<String, String> = {table}::table\n        \
             .filter({table}::id.eq_any({name}_ids))\n        \
             .select(({table}::id, {table}::{column}))\n        \
             .load::<(i64, {load_ty})>(&mut **db)\n        \
             .await?\n        \
             .into_iter()\n        \
             .map(|(id, label)| (id.to_string(), {label_expr}))\n        \
             .collect();"
        );
    }
    let columns = render_columns_vec(
        backend,
        pascal_name,
        snake_name,
        &list_fields,
        reference_displays,
        true,
        route_key_field,
        false,
        // `--belongs-to` is refused with `--i18n` (#1349): this section is spliced into the
        // parent's `show` handler, which has no `Locale` extractor.
        &scaffold_i18n::ViewLabels::disabled(),
    );

    // Select options for the inline form's other `references` columns. The parent FK gets an
    // empty slice: `exclude_parent_fk` drops its control, so loading them would waste a query.
    let mut option_loads = String::new();
    let mut option_args = String::new();
    for f in reference_fields {
        let name = &f.name;
        if name == fk {
            option_args.push_str(", &[]");
            continue;
        }
        let _ = writeln!(
            option_loads,
            "    let {name}_options = {name}_select_options(&mut *db).await?;"
        );
        let _ = write!(option_args, ", &{name}_options");
    }
    // A create form: keep state-machine columns (the initial state), no lock version, plus
    // `true` for the nested-only FK exclusion.
    let form_exclude_state = if has_state_machine { ", false" } else { "" };
    let form_lock = if has_lock_version { ", None" } else { "" };
    // This query is hand-written, so it filters soft-deleted rows itself; the flat index gets
    // that from the repository.
    let deleted_filter = if soft_delete {
        format!("\n        .filter({plural}::deleted_at.is_null())")
    } else {
        String::new()
    };

    // When the flat index is owner-scoped, the nested list must be too (#1125/#1830), or it
    // would disclose every user's children of a parent, including via the parent's public show
    // page. The scoping lives in `children_section_with`, so both the nested page and the parent's
    // show view inherit it. The `AppState`/`Session` pair is always in the signature (the parent
    // side emits one fixed call shape), `_`-prefixed when there is no owner column.
    let (state_param, session_param, owner_prelude, owner_filter) = owner_scoped.map_or_else(
        || (
            "_state: &autumn_web::AppState",
            "_session: &autumn_web::session::Session",
            String::new(),
            String::new(),
        ),
        |owner_col| (
            "state: &autumn_web::AppState",
            "session: &autumn_web::session::Session",
            "    let ctx = autumn_web::authorization::PolicyContext::from_request(state, session).await;\n    let owner_id = ctx.user_id_i64().unwrap_or(-1);\n"
                .to_owned(),
            format!("\n        .filter({plural}::{owner_col}.eq(owner_id))"),
        ),
    );
    // `#[secured]` exactly when the flat index is: an owner-scoped list only means something to a
    // signed-in user.
    let nested_index_secured = if owner_scoped.is_some() {
        "#[secured]\n"
    } else {
        ""
    };

    // A nested create runs the same `authorize_create` check as the flat `create` (#1125).
    let authz_call = if authorize {
        format!(
            "    autumn_web::authorization::authorize_create::<{pascal_name}>(&state, &session).await?;\n"
        )
    } else {
        String::new()
    };
    // `_`-prefixed in lockstep with `state_param`/`session_param`.
    let (state_arg, session_arg) = if owner_scoped.is_some() {
        ("state", "session")
    } else {
        ("_state", "_session")
    };

    // A duplicate on a `unique` column becomes an inline field error at 422, not a 500, as in
    // the flat create (#1032).
    let insert_record = insert_record_expr(fields);
    let insert_block = if has_unique {
        format!(
            "    let result: AutumnResult<()> = async {{\n        \
             diesel::insert_into({plural}::table)\n            \
             .values({insert_record})\n            \
             .execute(&mut *db)\n            .await?;\n        \
             Ok(())\n    \
             }}.await;\n    \
             if let Err(err) = result {{\n        \
             if let Some((field, message)) = autumn_web::error::unique_violation_field(&err, UNIQUE_CONSTRAINTS) {{\n            \
             let mut errors = std::collections::HashMap::new();\n            \
             errors.insert(field.to_string(), vec![message.to_string()]);\n            \
             let changeset = Changeset::from_errors(changeset.into_inner(), errors);\n            \
             let view = nested_view(&mut db, *{fk}, &PageRequest::default(), &changeset, {flash_arg}, &state, &session, csrf.as_ref(), csrf_field.as_ref(), submit_token.as_ref(), submit_field.as_ref()).await?;\n            \
             return Ok((autumn_web::reexports::http::StatusCode::UNPROCESSABLE_ENTITY, view).into_response());\n        \
             }}\n        \
             return Err(err);\n    \
             }}\n"
        )
    } else {
        format!(
            "    diesel::insert_into({plural}::table)\n        \
             .values({insert_record})\n        \
             .execute(&mut *db)\n        .await?;\n"
        )
    };

    format!(
        r#"

/// Render one {parent_snake}'s {plural} — the paginated child list plus the
/// inline "add" form posting to `POST {route}` (issue #1323).
///
/// `pub` on purpose: the {parent_snake} resource's generated `show` view calls
/// it, and so can any hand-written page that wants the same section. Takes the
/// connection by `&mut` so one page can render several children off it.
#[allow(clippy::too_many_arguments)]
pub async fn children_section(
    db: &mut Db,
    {fk}: i64,
    page_req: &PageRequest,
    {state_param},
    {session_param},
    csrf: Option<&CsrfToken>,
    csrf_field: Option<&CsrfFormField>,
    submit_token: Option<&SubmitToken>,
    submit_field: Option<&SubmitFormField>,
) -> AutumnResult<Markup> {{
    children_section_with(
        db,
        {fk},
        page_req,
        &Changeset::new({pascal_name}Form::default()),
        {state_arg},
        {session_arg},
        csrf,
        csrf_field,
        submit_token,
        submit_field,
    )
    .await
}}

/// The shared body behind [`children_section`], also used by `nested_create`'s
/// 422 re-render — which hands it the *invalid* changeset so the inline form
/// comes back with the submitted values and per-field errors intact (#1124).
#[allow(clippy::too_many_arguments)]
async fn children_section_with(
    db: &mut Db,
    {fk}: i64,
    page_req: &PageRequest,
    changeset: &Changeset<{pascal_name}Form>,
    {state_param},
    {session_param},
    csrf: Option<&CsrfToken>,
    csrf_field: Option<&CsrfFormField>,
    submit_token: Option<&SubmitToken>,
    submit_field: Option<&SubmitFormField>,
) -> AutumnResult<Markup> {{
{owner_prelude}    let total: i64 = {plural}::table
        .filter({plural}::{fk}.eq({fk})){deleted_filter}{owner_filter}
        .count()
        .get_result(&mut **db)
        .await?;
    let items: Vec<{pascal_name}> = {plural}::table
        .filter({plural}::{fk}.eq({fk})){deleted_filter}{owner_filter}
        .select({pascal_name}::as_select())
        .order({plural}::id.desc())
        .limit(page_req.limit())
        .offset(page_req.offset())
        .load(&mut **db)
        .await?;
    let page_data: Page<{pascal_name}> = Page::new(items, total, page_req);
{label_loads}{columns}{option_loads}    let nested_base = paths::nested_index({fk});
    Ok(html! {{
        section id="{parent_snake}-{plural}" aria-labelledby="{parent_snake}-{plural}-heading" {{
            h2 id="{parent_snake}-{plural}-heading" {{ "{pascal_name}s" }}
            (autumn_web::widgets::data_table(&page_data.content, &columns, &autumn_web::widgets::DataTableConfig::new("No {plural} yet.").base_path(&nested_base)))
            (pagination_nav(&page_data, &PagerOptions::new(&nested_base)))
            h3 {{ "Add {pascal_name}" }}
            ({snake_name}_form_for(changeset, paths::nested_create({fk}), "Add {pascal_name}", csrf, csrf_field, submit_token, submit_field{option_args}{form_exclude_state}{form_lock}, true))
        }}
    }})
}}

/// Confirm the parent {parent_snake} exists, so a request naming one that does
/// not answers **404** rather than a plausible-looking empty list — and so a
/// nested create fails as a not-found instead of surfacing the foreign-key
/// constraint violation as a 500.
///
/// Only the routes that take the id from an untrusted URL call this; the
/// parent's own `show` view already loaded the row before it renders the
/// section, so it pays nothing.
async fn require_{parent_snake}(db: &mut Db, {fk}: i64) -> AutumnResult<()> {{
    {parent_plural}::table
        .find({fk})
        .select({parent_plural}::id)
        .first::<i64>(&mut **db)
        .await
        .map_err(AutumnError::not_found)?;
    Ok(())
}}

/// The standalone page wrapper around [`children_section_with`] — shared by
/// `nested_index` and `nested_create`'s 422 re-render so both render the same
/// document.
#[allow(clippy::too_many_arguments)]
async fn nested_view(
    db: &mut Db,
    {fk}: i64,
    page_req: &PageRequest,
    changeset: &Changeset<{pascal_name}Form>,
    flash: Markup,
    state: &autumn_web::AppState,
    session: &autumn_web::session::Session,
    csrf: Option<&CsrfToken>,
    csrf_field: Option<&CsrfFormField>,
    submit_token: Option<&SubmitToken>,
    submit_field: Option<&SubmitFormField>,
) -> AutumnResult<Markup> {{
    require_{parent_snake}(db, {fk}).await?;
    let section = children_section_with(db, {fk}, page_req, changeset, state, session, csrf, csrf_field, submit_token, submit_field).await?;
    Ok({layout_fn}(&format!("{pascal_name}s for {parent_pascal} #{{{fk}}}"), {cp_nested}flash, html! {{
        h1 {{ "{pascal_name}s for {parent_pascal} #" ({fk}) }}
        (section)
        (autumn_web::a11y::Link::new(crate::routes::{parent_plural}::paths::show({fk}), "Back to {parent_pascal}"))
    }}))
}}

/// `GET {route}` — one {parent_snake}'s {plural}, and only that {parent_snake}'s.
///
/// Paginated through the same `PageRequest` extractor the flat index uses:
/// `?page=N&size=M`, clamped silently rather than 400ing.
{nested_index_secured}#[get("{route}", name = "nested_index")]
#[allow(clippy::too_many_arguments)]
pub async fn nested_index(
    {fk}: Path<i64>,
    page_req: PageRequest,
    mut db: Db,
    flash: Flash,
    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,
    session: autumn_web::session::Session,
    csrf: Option<CsrfToken>,
    csrf_field: Option<CsrfFormField>,
    submit_token: Option<SubmitToken>,
    submit_field: Option<SubmitFormField>,
) -> AutumnResult<Markup> {{
    nested_view(&mut db, *{fk}, &page_req, &Changeset::new({pascal_name}Form::default()), {flash_arg}, &state, &session, csrf.as_ref(), csrf_field.as_ref(), submit_token.as_ref(), submit_field.as_ref()).await
}}

/// `POST {route}` — create one {snake_name} under its parent {parent_snake}.
#[secured]
#[post("{route}", name = "nested_create")]
pub async fn nested_create(
    {fk}: Path<i64>,
    flash: Flash,
    csrf: Option<CsrfToken>,
    csrf_field: Option<CsrfFormField>,
    submit_token: Option<SubmitToken>,
    submit_field: Option<SubmitFormField>,
    mut db: Db,
    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,
    session: autumn_web::session::Session,
    body: Bytes,
) -> AutumnResult<autumn_web::reexports::axum::response::Response> {{
    use autumn_web::reexports::axum::response::IntoResponse as _;
{authz_call}    let mut form = decode_form(body)?;
    // SECURITY: the parent is the ROUTE, never the payload. The nested form
    // renders no control for `{fk}` (see `exclude_parent_fk`), and this
    // overwrite — before validation, before the insert — means a hand-crafted
    // body carrying its own `{fk}` cannot re-parent the {snake_name}.
    form.{fk} = {fk}.to_string();
    let changeset = form.into_changeset();
    if !changeset.is_valid() {{
        let view = nested_view(&mut db, *{fk}, &PageRequest::default(), &changeset, {flash_arg}, &state, &session, csrf.as_ref(), csrf_field.as_ref(), submit_token.as_ref(), submit_field.as_ref()).await?;
        return Ok((autumn_web::reexports::http::StatusCode::UNPROCESSABLE_ENTITY, view).into_response());
    }}
    let new = into_new(changeset.data())?;
    require_{parent_snake}(&mut db, *{fk}).await?;
{insert_block}    flash.success("{pascal_name} created").await;
    Ok(autumn_web::Redirect::to(&crate::routes::{parent_plural}::paths::show(*{fk})).into_response())
}}
"#
    )
}

/// The `UNIQUE_CONSTRAINTS` module-level const the generated `create`/
/// `update` handlers pass to `autumn_web::error::unique_violation_field`
/// (issue #1032) — one `(constraint_name, field_name, message)` triple per
/// `unique` field, where `constraint_name` matches the name
/// `schema_edit::unique_index_sql` gives the migration's `CREATE UNIQUE
/// INDEX` (`idx_<table>_<field>_unique`).
pub(super) fn render_unique_constraints_const(
    plural: &str,
    unique_fields: &[&Field],
    all_fields: &[Field],
) -> String {
    use std::fmt::Write as _;
    let mut entries = String::new();
    for f in unique_fields {
        let index_name = unique_index_name(plural, &f.name, all_fields);
        let _ = write!(
            entries,
            "(\"{index_name}\", \"{name}\", \"has already been taken\"),\n    ",
            name = f.name
        );
    }
    format!("const UNIQUE_CONSTRAINTS: &[(&str, &str, &str)] = &[\n    {entries}];\n")
}

pub(super) fn render_update_changeset_expr(pascal_name: &str, fields: &[Field]) -> String {
    use std::fmt::Write;
    let mut out = format!("Update{pascal_name} {{\n");
    for f in fields {
        let name = &f.name;
        writeln!(
            out,
            "        {name}: autumn_web::hooks::Patch::Set(new.{name}.clone()),"
        )
        .unwrap();
    }
    out.push_str("    }");
    out
}

/// Validity window of the signed attachment URLs the scaffolded show/edit views
/// render (issue #1236). Long enough to browse a detail page and click through
/// to the file, short enough that a copied link isn't a durable capability.
pub(super) const ATTACHMENT_URL_TTL_SECS: u64 = 300;

/// Wrap the new/edit view bodies in a block expression when either needs a
/// prelude: `option_loads` for `references` selects (issue #1146/#1750) and
/// `edit_attachment_url_binds` for the signed attachment URLs the edit view
/// renders (issue #1236). Both bodies splice into a GET handler AND into the
/// matching 422 re-render, so the prelude has to travel inside the body string
/// rather than sit in one handler — otherwise the two sites drift.
///
/// Only the edit body ever carries attachment binds: a new record has no
/// stored file to render.
pub(super) fn wrap_form_bodies(
    new_form_layout: String,
    edit_form_layout: String,
    option_loads: &str,
    edit_attachment_url_binds: &str,
    // Bindings only the new form needs: the localized display name its "New {Model}" title and
    // heading use (#1349). Empty without `--i18n`.
    new_form_binds: &str,
) -> (String, String) {
    let new_body = if option_loads.is_empty() && new_form_binds.is_empty() {
        new_form_layout
    } else {
        format!("{{\n{new_form_binds}{option_loads}        {new_form_layout}\n    }}")
    };
    let edit_body = if option_loads.is_empty() && edit_attachment_url_binds.is_empty() {
        edit_form_layout
    } else {
        format!("{{\n{option_loads}{edit_attachment_url_binds}        {edit_form_layout}\n    }}")
    };
    (new_body, edit_body)
}

/// Whether any field in `fields` is a file attachment.
pub(super) fn has_attachment_fields(fields: &[Field]) -> bool {
    fields.iter().any(|f| f.kind.is_attachment())
}

/// Whether the scaffold declares any `richtext` column (issue #1255).
///
/// Gates the `markdown` feature on the project's `autumn-web` dependency, the
/// generated `POST /{plural}/preview/{field}` routes, and their submit-token
/// exemption.
pub(super) fn has_rich_text_fields(fields: &[Field]) -> bool {
    fields.iter().any(|f| f.kind.is_rich_text())
}

/// The `richtext` columns of a scaffold, in declaration order (issue #1255).
pub(super) fn rich_text_fields(fields: &[Field]) -> Vec<&Field> {
    fields.iter().filter(|f| f.kind.is_rich_text()).collect()
}

/// The Markdown toolbar above a rich-text editor, as
/// `(key, English name, Markdown syntax)` (issue #2227). Mirrors
/// `RICH_TEXT_TOOLBAR` in `autumn-web`, entry for entry.
///
/// Only the NAME goes through the bundle. A Markdown marker such as `**bold**`
/// is the syntax the user must type. It reads the same in every locale, so it
/// stays a literal. The keys are `common.*` because the toolbar reads the same
/// above every rich-text column in a project.
pub(super) const RICH_TEXT_CHROME_CONTROLS: &[(&str, &str, &str)] = &[
    ("common.richtext.bold", "Bold", "**bold**"),
    ("common.richtext.italic", "Italic", "_italic_"),
    ("common.richtext.link", "Link", "[text](url)"),
    ("common.richtext.code", "Code", "`code`"),
    ("common.richtext.list", "List", "- item"),
    ("common.richtext.heading", "Heading", "# Heading"),
    ("common.richtext.quote", "Quote", "> quote"),
];

/// The hint under a rich-text editor, as `autumn-web` writes it. Kept here
/// verbatim so an `en` app reads the same with the flag on or off.
pub(super) const RICH_TEXT_CHROME_HINT: &str =
    "Markdown supported. HTML is not allowed and is shown as plain text.";

/// Emit the `let l_rt_… = …;` bindings the `--i18n` form helper hands to
/// `RichTextLabels` (issue #2227). This returns an empty string without the
/// flag, and for a scaffold with no rich-text column. Either way, the plain
/// output is unchanged.
///
/// This uses one binding per label, not one builder chain. `RichTextLabels`
/// borrows every string. A `t!(locale, …)` temporary built inside a chain
/// would drop before the form uses it.
pub(super) fn render_rich_text_label_binds(
    fields: &[Field],
    labels: &scaffold_i18n::ViewLabels,
) -> String {
    use std::fmt::Write as _;
    if !labels.enabled() || !has_rich_text_fields(fields) {
        return String::new();
    }
    let mut out = String::with_capacity(RICH_TEXT_CHROME_CONTROLS.len() * 80 + 400);
    let _ = writeln!(
        out,
        "    let l_rt_toolbar = {};",
        labels.lit("common.richtext.toolbar", "Markdown formatting")
    );
    let _ = writeln!(
        out,
        "    let l_rt_hint = {};",
        labels.lit("common.richtext.hint", RICH_TEXT_CHROME_HINT)
    );
    let _ = writeln!(
        out,
        "    let l_rt_preview = {};",
        labels.lit("common.richtext.preview", "Preview")
    );
    let mut entries = String::new();
    for (key, english, syntax) in RICH_TEXT_CHROME_CONTROLS {
        let ident = key.rsplit('.').next().unwrap_or(key);
        let _ = writeln!(out, "    let l_rt_{ident} = {};", labels.lit(key, english));
        let _ = write!(entries, "\n        (l_rt_{ident}.as_str(), \"{syntax}\"),");
    }
    let _ = writeln!(out, "    let l_rt_controls = [{entries}\n    ];");
    let _ = writeln!(
        out,
        "    let l_rt_labels = autumn_web::form::RichTextLabels::new()\n        \
         .toolbar_group(&l_rt_toolbar)\n        \
         .controls(&l_rt_controls)\n        \
         .hint(&l_rt_hint)\n        \
         .preview_heading(&l_rt_preview);"
    );
    out
}

/// Emit the `FormModel` delegation impl for the generated `{Pascal}Form`
/// (issue #1135). `form_for` derives its controls from the changeset's own
/// type, and the `#[model]` derive already produces the field descriptors on
/// `{Pascal}` — same field names, same declaration order, and both exclude
/// the primary key and `#[default]` columns — so the form struct simply
/// reuses the model's list instead of restating it.
pub(super) fn render_form_model_impl(pascal_name: &str) -> String {
    format!(
        "/// `form_for` field descriptors (issue #1135): delegate to the\n\
         /// `#[model]`-derived implementation on `{pascal_name}` so the rendered form\n\
         /// always tracks the model's columns.\n\
         impl autumn_web::form::FormModel for {pascal_name}Form {{\n    \
         fn form_fields() -> Vec<autumn_web::form::FormField> {{\n        \
         <{pascal_name} as autumn_web::form::FormModel>::form_fields()\n    \
         }}\n\
         }}"
    )
}

/// Render the shared `{snake}_form_for` helper the generated views call
/// (issue #1135): one `form_for` call renders the open `<form>` tag, the CSRF
/// hidden input, one type-appropriate control per `FormModel` field (with
/// pre-filled values and inline errors from the changeset), and the submit
/// button — so `new_form`, `edit_form`, and both 422 re-render branches carry
/// zero per-column view code, and adding a model column requires no view
/// edits.
///
/// The scaffold layers on only what the derive can't know statically:
/// - enum columns are promoted to a `Select` with one option per declared
///   variant plus a blank placeholder (the derive sees an opaque Rust enum
///   type and falls back to a text control);
/// - decimal columns pin the browser `step` to the column's declared scale
///   (the derive emits a free `step="any"`, losing the column's actual
///   smallest representable increment);
/// - attachment columns are promoted to `FieldControl::File` (issue #1236).
///   The derive sees an opaque `Blob` column and falls back to a text control;
///   the override renders a plain `<input type="file">` (no hidden presign
///   key) and flips the whole form to `enctype="multipart/form-data"`, which
///   is what makes the zero-JavaScript upload work on submit. It renders the
///   same inline-error/ARIA skeleton as the derived controls, so changeset
///   errors on the attachment still surface. A file input can't be
///   repopulated, so the *currently stored* attachment is rendered next to it
///   by the edit view (see `attachment_link`);
/// - `references` columns are promoted to a `Select` over the referenced
///   table's ids (issue #1135 AC 2). The options are runtime data, so the
///   helper takes one `{column}_options: &[(String, String)]` parameter per
///   reference and the calling handlers load them (see the generated
///   `{column}_select_options` loader). Columns named in
///   `missing_reference_targets` (their referenced model isn't in the
///   project, so there is no schema entry to load options from) keep the
///   derived numeric id input instead — the plan carries a warning saying
///   how to get the select.
#[allow(
    clippy::too_many_lines,
    reason = "one per-field match building the form_for builder calls plus the \
              constrained-field/attachment append markup — a single cohesive template"
)]
pub(super) fn render_form_for_helper(
    pascal_name: &str,
    snake_name: &str,
    fields: &[Field],
    // Relabels every control through `{snake}.field.{name}` under `--i18n` (#1349); identity
    // otherwise.
    labels: &scaffold_i18n::ViewLabels,
    missing_reference_targets: &BTreeSet<String>,
    // Rust type of the `lock_version` column (#1318); `None` without optimistic locking.
    lock_version_ty: Option<&str>,
    // The parent FK under `--belongs-to` (#1323). `Some` adds the `exclude_parent_fk` flag the
    // nested create form passes to drop that control.
    parent_fk: Option<&str>,
) -> String {
    use std::fmt::Write as _;
    let mut extra_params = String::new();
    let mut preludes = String::new();
    let mut builder_calls = String::new();
    let mut appends = String::new();
    for f in fields {
        let name = &f.name;
        match f.kind {
            FieldKind::Attachment => {
                // The derive sees an opaque `Blob` and falls back to a text control (#1236).
                // `FieldControl::File` flips the form to `multipart/form-data`, so uploads work
                // without JavaScript, and keeps the inline-error/ARIA skeleton.
                let _ = write!(
                    builder_calls,
                    "\n        .override_field(\"{name}\", autumn_web::form::FieldControl::File)"
                );
            }
            FieldKind::Json => {
                // The derive falls back to a single-line text control for `serde_json::Value`;
                // a textarea fits a real JSON object (#1341).
                let _ = write!(
                    builder_calls,
                    "\n        .override_field(\"{name}\", autumn_web::form::FieldControl::Textarea)"
                );
            }
            FieldKind::Enum => {
                let (placeholder_key, placeholder) = if f.nullable {
                    ("common.select.unset", "— Unset —")
                } else {
                    ("common.select.prompt", "— Select —")
                };
                // `.into()` yields `String` from both a `&str` literal and a `t!` result.
                let mut options = format!(
                    "(\"\".into(), {}.into())",
                    labels.lit(placeholder_key, placeholder)
                );
                for v in &f.variants {
                    let vlabel = humanize_label(v);
                    let vexpr =
                        labels.lit(&format!("{snake_name}.field.{name}.option.{v}"), &vlabel);
                    let _ = write!(options, ", (\"{v}\".into(), {vexpr}.into())");
                }
                let _ = write!(
                    builder_calls,
                    "\n        .override_field(\"{name}\", autumn_web::form::FieldControl::Select {{ options: vec![{options}] }})"
                );
            }
            FieldKind::RichText => {
                // A rich-text column renders a Markdown editor with an htmx preview wired to
                // `POST /{plural}/preview/{field}` (#1255). It is a whole labeled control, not a
                // `FieldControl`, so it uses `.exclude()` plus `.append()`. The token-field
                // variant makes the preview's `hx-params` name the configured submit-token field
                // (#1843). `rich_text_area_*` takes `&str`, so the label borrows.
                let label =
                    labels.lit_ref(&format!("{snake_name}.field.{name}"), &humanize_label(name));
                // A non-nullable column takes the `required_*` variant: `TEXT NOT NULL` accepts
                // `""`, so otherwise an empty editor would persist a blank body.
                let helper = if f.nullable {
                    "rich_text_area_htmx_with_token_field"
                } else {
                    "required_rich_text_area_htmx_with_token_field"
                };
                // autumn-web builds the editor chrome (toolbar, hint, preview heading). Under
                // `--i18n` the `_with_labels` variant takes it from `l_rt_labels`, bound once
                // above the form since it is the same for every rich-text column (#2227).
                let (variant, labels_arg) = if labels.enabled() {
                    ("_with_labels", ", &l_rt_labels")
                } else {
                    ("", "")
                };
                let _ = write!(builder_calls, "\n        .exclude(\"{name}\")");
                let _ = write!(
                    appends,
                    "\n        .append(autumn_web::form::{helper}{variant}(\
                     changeset, \"{name}\", {label}, &paths::preview_{name}(), \
                     submit_field.map_or(\"_submit_token\", |f| f.0.as_str()){labels_arg}))"
                );
            }
            FieldKind::Decimal { scale, .. } => {
                let step = decimal_step(scale);
                let _ = write!(
                    builder_calls,
                    "\n        .override_field(\"{name}\", autumn_web::form::FieldControl::Number {{ step: Some(\"{step}\".into()) }})"
                );
            }
            // A blank slug is derived on create (#1260), so the control must not be `required`
            // even though the column is `NOT NULL`, or the browser blocks the submit. The derive
            // marks it required (a slug is never `Option`), hence the `.exclude()` + `.append()`.
            FieldKind::Slug => {
                let label =
                    labels.lit(&format!("{snake_name}.field.{name}"), &humanize_label(name));
                let _ = write!(builder_calls, "\n        .exclude(\"{name}\")");
                let _ = write!(
                    appends,
                    "\n        .append(html! {{\n            \
                     @let errors = changeset.errors_for(\"{name}\");\n            \
                     div id=\"{name}-field\" class=\"autumn-field\" {{\n                \
                     (autumn_web::a11y::TextField::new(\"{name}\")\n                    \
                     .label({label})\n                    \
                     .label_class(\"autumn-field__label\")\n                    \
                     .input_type(\"text\")\n                    \
                     .value(changeset.field_value(\"{name}\").unwrap_or_default())\n                    \
                     .class(if errors.is_empty() {{ \"autumn-field__input\" }} else {{ \"autumn-field__input autumn-field__input--invalid\" }})\n                    \
                     .aria_invalid(!errors.is_empty())\n                    \
                     .described_by(if errors.is_empty() {{ \"\" }} else {{ \"{name}-error\" }}))\n                \
                     @if !errors.is_empty() {{\n                    \
                     div id=\"{name}-error\" role=\"alert\" class=\"autumn-field__errors\" {{\n                        \
                     @for error in errors {{ p class=\"autumn-field__error\" {{ (error) }} }}\n                    \
                     }}\n                \
                     }}\n            \
                     }}\n        \
                     }})"
                );
            }
            FieldKind::References => {
                // Render a select over the referenced table's ids instead of the derived number
                // input. The blank first option gives required selects native "please select"
                // behavior and lets nullable ones unset. If the referenced model is missing, the
                // option loader could not compile, so keep the number input.
                if missing_reference_targets.contains(name) {
                    continue;
                }
                let (placeholder_key, placeholder) = if f.nullable {
                    ("common.select.unset", "— Unset —")
                } else {
                    ("common.select.prompt", "— Select —")
                };
                let placeholder_expr = labels.expr(
                    placeholder_key,
                    placeholder,
                    &format!("\"{placeholder}\".to_string()"),
                    &[],
                );
                let _ = write!(extra_params, ",\n    {name}_options: &[(String, String)]");
                let _ = write!(
                    preludes,
                    "    let mut {name}_select = vec![(String::new(), {placeholder_expr})];\n    \
                     {name}_select.extend({name}_options.iter().cloned());\n"
                );
                let _ = write!(
                    builder_calls,
                    "\n        .override_field(\"{name}\", autumn_web::form::FieldControl::Select {{ options: {name}_select }})"
                );
            }
            // The derive renders a nullable `bool` as a tri-state select with hardcoded English
            // option labels. Under `--i18n`, override it with translated labels, keeping the
            // `""`/`"true"`/`"false"` values so form parsing is unaffected.
            FieldKind::Bool if f.nullable && labels.enabled() => {
                let mut options = format!(
                    "(\"\".into(), {}.into())",
                    labels.lit("common.select.unset", "— Unset —")
                );
                for (value, key, english) in
                    [("true", "common.yes", "Yes"), ("false", "common.no", "No")]
                {
                    let _ = write!(
                        options,
                        ", (\"{value}\".into(), {}.into())",
                        labels.lit(key, english)
                    );
                }
                let _ = write!(
                    builder_calls,
                    "\n        .override_field(\"{name}\", autumn_web::form::FieldControl::Select {{ options: vec![{options}] }})"
                );
            }
            // A `phone` or `color` column is a `String` with its own native control (#3405). A
            // `time` column needs none: the derive maps `civil::Time` to `FieldControl::Time`.
            _ if f.constraints.widget.is_some() => {
                if let Some(widget) = f.constraints.widget {
                    let _ = write!(
                        builder_calls,
                        "\n        .override_field(\"{name}\", autumn_web::form::FieldControl::{})",
                        widget.field_control()
                    );
                }
            }
            // A field with DSL constraints (#1388) needs HTML5 attributes the derived control
            // cannot express (`minlength`, `max`, `type="email"`, ...), so it is replaced with an
            // equivalent control. The value is re-filled from the changeset for the 422 re-render.
            _ => {
                if let Some((input_type, _)) = html5_constraint_spec(f) {
                    let label =
                        labels.lit(&format!("{snake_name}.field.{name}"), &humanize_label(name));
                    let _ = write!(builder_calls, "\n        .exclude(\"{name}\")");
                    if matches!(f.kind, FieldKind::Text) && input_type == "text" {
                        // A constrained `text` column is long-form, so it gets a `<textarea>`
                        // (`a11y::TextArea`, #1933). `text{email}`/`text{url}` need an input
                        // type, so they take the `<input>` branch below. A textarea honours only
                        // the length rules and `required`; `type`, `min` and `max` are dropped.
                        let constraint_builders = html5_constraint_builder_calls(f)
                            .map(|(_, calls)| calls)
                            .unwrap_or_default();
                        let required_builders = if f.nullable {
                            ""
                        } else {
                            ".required().aria_required()"
                        };
                        let _ = write!(
                            appends,
                            "\n        .append(html! {{\n            \
                             @let errors = changeset.errors_for(\"{name}\");\n            \
                             div id=\"{name}-field\" class=\"autumn-field\" {{\n                \
                             (autumn_web::a11y::TextArea::new(\"{name}\")\n                    \
                             .label({label})\n                    \
                             .label_class(\"autumn-field__label\")\n                    \
                             .value(changeset.field_value(\"{name}\").unwrap_or_default())\n                    \
                             {constraint_builders}{required_builders}\n                    \
                             .class(if errors.is_empty() {{ \"autumn-field__input\" }} else {{ \"autumn-field__input autumn-field__input--invalid\" }})\n                    \
                             .aria_invalid(!errors.is_empty())\n                    \
                             .described_by(if errors.is_empty() {{ \"\" }} else {{ \"{name}-error\" }}))\n                \
                             @if !errors.is_empty() {{\n                    \
                             div id=\"{name}-error\" role=\"alert\" class=\"autumn-field__errors\" {{\n                        \
                             @for error in errors {{ p class=\"autumn-field__error\" {{ (error) }} }}\n                    \
                             }}\n                \
                             }}\n            \
                             }}\n        \
                             }})"
                        );
                    } else {
                        // A single-line `<input>` via `a11y::TextField` (#1706).
                        let constraint_builders = html5_constraint_builder_calls(f)
                            .map(|(_, calls)| calls)
                            .unwrap_or_default();
                        let required_builders = if f.nullable {
                            ""
                        } else {
                            ".required().aria_required()"
                        };
                        let _ = write!(
                            appends,
                            "\n        .append(html! {{\n            \
                             @let errors = changeset.errors_for(\"{name}\");\n            \
                             div id=\"{name}-field\" class=\"autumn-field\" {{\n                \
                             (autumn_web::a11y::TextField::new(\"{name}\")\n                    \
                             .label({label})\n                    \
                             .label_class(\"autumn-field__label\")\n                    \
                             .input_type(\"{input_type}\")\n                    \
                             .value(changeset.field_value(\"{name}\").unwrap_or_default())\n                    \
                             {constraint_builders}{required_builders}\n                    \
                             .class(if errors.is_empty() {{ \"autumn-field__input\" }} else {{ \"autumn-field__input autumn-field__input--invalid\" }})\n                    \
                             .aria_invalid(!errors.is_empty())\n                    \
                             .described_by(if errors.is_empty() {{ \"\" }} else {{ \"{name}-error\" }}))\n                \
                             @if !errors.is_empty() {{\n                    \
                             div id=\"{name}-error\" role=\"alert\" class=\"autumn-field__errors\" {{\n                        \
                             @for error in errors {{ p class=\"autumn-field__error\" {{ (error) }} }}\n                    \
                             }}\n                \
                             }}\n            \
                             }}\n        \
                             }})"
                        );
                    }
                }
            }
        }
    }
    // One set of rich-text chrome bindings for the whole form (#2227), last in `preludes`.
    preludes.push_str(&render_rich_text_label_binds(fields, labels));
    // A state-machine column changes only through its transition route (#1326). The create form
    // keeps it (initial state); the edit form passes `exclude_state_fields = true` to drop it.
    // Without state-machine fields neither the parameter nor the block is emitted.
    let sm_field_names: Vec<&str> = fields
        .iter()
        .filter(|f| f.state_machine.is_some())
        .map(|f| f.name.as_str())
        .collect();
    let sm_exclude_block = if sm_field_names.is_empty() {
        String::new()
    } else {
        let _ = write!(extra_params, ",\n    exclude_state_fields: bool");
        let mut excludes = String::new();
        for name in &sm_field_names {
            let _ = write!(excludes, "\n        form = form.exclude(\"{name}\");");
        }
        // Ends at a newline, not an indent: the template supplies the next line's indent.
        format!("\n    if exclude_state_fields {{{excludes}\n    }}\n")
    };
    // The optimistic-locking version is a hidden field inside the `<form>` that `form_for`
    // renders, so it is injected here (#1318). The edit call passes `Some(version)`, the create
    // call `None`.
    let lock_version_block = lock_version_ty.map_or_else(String::new, |ty| {
        let _ = write!(extra_params, ",\n    lock_version: Option<{ty}>");
        // Prepended after the submit token, which must stay the first field: `prepend` renders
        // in call order, and `SubmitTokenLayer` scans only the body's first chunk (#1360).
        "    if let Some(version) = lock_version {\n        \
         form = form.prepend(html! { input type=\"hidden\" name=\"lock_version\" value=(version); });\n    \
         }\n    "
            .to_owned()
    });
    // The nested create form takes its parent from the URL, so it drops the parent FK control
    // (#1323): the nested call passes `exclude_parent_fk = true`, the flat forms `false`.
    let parent_fk_block = parent_fk.map_or_else(String::new, |name| {
        let _ = write!(extra_params, ",\n    exclude_parent_fk: bool");
        format!("    if exclude_parent_fk {{\n        form = form.exclude(\"{name}\");\n    }}\n")
    });
    // Under `--i18n` the helper takes the locale by value (#1349): `t!` expands to
    // `Locale::t(&locale, …)`, which a `&Locale` binding would turn into `&&Locale`.
    let form_for_locale_param = if labels.enabled() {
        "locale: Locale,\n    "
    } else {
        ""
    };
    // Relabel each derived control with the same key the index header and show row use, so one
    // translation serves all three.
    if labels.enabled() {
        for f in fields {
            let name = &f.name;
            let _ = write!(
                builder_calls,
                "\n        .override_label(\"{name}\", {})",
                labels.lit(&format!("{snake_name}.field.{name}"), &humanize_label(name))
            );
        }
    }
    format!(
        "/// Render the create/edit form in a single `form_for` call (issue #1135).\n\
         ///\n\
         /// Controls, labels, pre-filled values, and inline errors all derive from\n\
         /// `{pascal_name}Form`'s `FormModel` field descriptors, so adding a model\n\
         /// column requires no edits here — any enum/decimal/attachment overrides\n\
         /// below are the only schema-specific lines, and regeneration maintains\n\
         /// them.\n\
         #[allow(clippy::too_many_arguments)]\n\
         fn {snake_name}_form_for(\n    \
         {form_for_locale_param}changeset: &Changeset<{pascal_name}Form>,\n    \
         action: String,\n    \
         submit_label: &str,\n    \
         csrf: Option<&CsrfToken>,\n    \
         csrf_field: Option<&CsrfFormField>,\n    \
         submit_token: Option<&SubmitToken>,\n    \
         submit_field: Option<&SubmitFormField>{extra_params},\n\
         ) -> Markup {{\n\
         {preludes}    \
         let mut form = autumn_web::form::form_for(changeset, action, \"post\")\n        \
         .submit_label(submit_label){builder_calls}{appends};\n{sm_exclude_block}{parent_fk_block}    \
         // Emit the one-time submit token at the FRONT of the form (issue #1360):\n    \
         // `SubmitTokenLayer` only scans the first chunk of the URL-encoded body,\n    \
         // so a large earlier textarea could otherwise push an appended token past\n    \
         // the scan cap and leave duplicate submits unguarded.\n    \
         form = form.prepend(submit_token_input(submit_token, submit_field));\n{lock_version_block}    \
         if let Some(csrf) = csrf {{\n        \
         form = form.csrf(csrf.token());\n    \
         }}\n    \
         if let Some(field) = csrf_field {{\n        \
         form = form.csrf_field_name(field.0.as_str());\n    \
         }}\n    \
         form.render()\n\
         }}\n\n"
    )
}

/// Render one async `{column}_select_options` loader per `references` column
/// (issue #1135 AC 2: "references→select"). Each loader queries the
/// referenced table's ids and returns them as `(value, label)` pairs for the
/// `Select` override in the shared `{snake}_form_for` helper. Every handler
/// that renders the form (`new_form`, `edit_form`, and the `create`/`update`
/// 422 re-render branches) calls the loaders before rendering.
///
/// Labels are the raw id rendered as a string: which referenced-table column
/// makes a human-friendly label is a display decision the generator can't
/// know, so the generated doc comment tells the author where to swap in a
/// real label column.
pub(super) fn render_reference_option_loaders(
    reference_fields: &[&Field],
    db_ty: &str,
    reference_displays: &BTreeMap<String, ReferenceDisplay>,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for f in reference_fields {
        let name = &f.name;
        let Some(table) = f.reference_table() else {
            continue;
        };
        match reference_displays.get(name) {
            // Load `(id, label)` pairs so the `<select>` shows a readable label, not the raw id
            // (#1146).
            Some(display) => {
                let column = &display.column;
                // A blank label leaves the option with no accessible name and trips the
                // `SelectOption::new` debug assert (#2666), so use the id.
                let (load_ty, label_expr) = if display.column_nullable {
                    (
                        "Option<String>",
                        "label.filter(|label| !autumn_web::a11y::is_blank(label)).unwrap_or_else(|| id.to_string())",
                    )
                } else {
                    (
                        "String",
                        "if autumn_web::a11y::is_blank(&label) { id.to_string() } else { label }",
                    )
                };
                let _ = write!(
                    out,
                    "/// Load the `(value, label)` select options for the `{name}` reference —\n\
                     /// one option per `{table}` row (value = id, label = `{column}`, or the\n\
                     /// id when `{column}` is blank), ordered by id (issues #1135, #1146).\n\
                     async fn {name}_select_options(db: &mut {db_ty}) -> AutumnResult<Vec<(String, String)>> {{\n    \
                     let rows: Vec<(i64, {load_ty})> = {table}::table\n        \
                     .select(({table}::id, {table}::{column}))\n        \
                     .order({table}::id.asc())\n        \
                     .load(&mut **db)\n        \
                     .await?;\n    \
                     Ok(rows.into_iter().map(|(id, label)| (id.to_string(), {label_expr})).collect())\n\
                     }}\n\n"
                );
            }
            // No string column to display, or the target model couldn't be parsed: the id is
            // both value and label.
            None => {
                let _ = write!(
                    out,
                    "/// Load the `(value, label)` select options for the `{name}` reference —\n\
                     /// one option per `{table}` row, ordered by id (issue #1135).\n\
                     ///\n\
                     /// `{table}` has no string column to label options with, so the id is\n\
                     /// used as both value and label — swap the `map` below to use a real\n\
                     /// label column once one exists.\n\
                     async fn {name}_select_options(db: &mut {db_ty}) -> AutumnResult<Vec<(String, String)>> {{\n    \
                     let ids: Vec<i64> = {table}::table\n        \
                     .select({table}::id)\n        \
                     .order({table}::id.asc())\n        \
                     .load(&mut **db)\n        \
                     .await?;\n    \
                     Ok(ids.into_iter().map(|id| (id.to_string(), id.to_string())).collect())\n\
                     }}\n\n"
                );
            }
        }
    }
    out
}

/// How a `references` field's parent row should be *displayed* (issue #1146):
/// the referenced `table`, the `column` whose value labels the parent, and
/// whether that column is nullable (`Option<String>`).
///
/// Resolved from the referenced model at scaffold time via
/// [`resolve_reference_display`] — an explicit `{label:col}` override, else a
/// `name`/`title`/first-string-column heuristic. `None` (no entry) means the
/// target has no string column, so the raw id is rendered as a fallback.
#[derive(Debug, Clone)]
pub(super) struct ReferenceDisplay {
    pub(super) column: String,
    pub(super) column_nullable: bool,
}

/// The `(name, nullable)` string (`String`/`Text`) columns of a `references`
/// field's target (issue #1146). For a **self-reference** (the target table is
/// the model being generated right now) there is no `src/models/<x>.rs` on disk
/// yet, so the columns come from the in-flight `own_fields`; every other target
/// is read from disk via [`crate::generate::model::model_string_columns`].
pub(super) fn target_string_columns(
    project_root: &Path,
    field: &Field,
    self_plural: &str,
    own_fields: &[Field],
) -> Vec<(String, bool)> {
    if field.reference_table().as_deref() == Some(self_plural) {
        own_fields
            .iter()
            .filter(|f| matches!(f.kind, FieldKind::String | FieldKind::Text))
            .map(|f| (f.name.clone(), f.nullable))
            .collect()
    } else {
        let base = field.name.strip_suffix("_id").unwrap_or(&field.name);
        crate::generate::model::model_string_columns(project_root, base)
    }
}

/// Resolve the display column for a `references` field against its target
/// model (issue #1146): an explicit `{label:col}` override wins; otherwise a
/// `name`/`title` column is preferred, else the first `String`/`Text` column.
/// Returns `None` when the target model has no string column (render the id).
///
/// A **self-reference** (the target table is the model being generated right
/// now — e.g. `Category category:references`) has no `src/models/<x>.rs` on
/// disk yet, so its display column is resolved from the in-flight `own_fields`
/// (the columns being generated this invocation) rather than the filesystem.
/// References to OTHER models still resolve via the on-disk lookup.
pub(super) fn resolve_reference_display(
    project_root: &Path,
    field: &Field,
    self_plural: &str,
    own_fields: &[Field],
) -> Option<ReferenceDisplay> {
    let base = field.name.strip_suffix("_id").unwrap_or(&field.name);
    let is_self_ref = field.reference_table().as_deref() == Some(self_plural);
    let columns = target_string_columns(project_root, field, self_plural, own_fields);
    let heuristic = || {
        columns
            .iter()
            .find(|(c, _)| c == "name")
            .or_else(|| columns.iter().find(|(c, _)| c == "title"))
            .or_else(|| columns.first())
            .map(|(c, n)| (c.clone(), *n))
    };
    let (column, column_nullable) = if let Some(label) = &field.constraints.label {
        if let Some((c, n)) = columns.iter().find(|(c, _)| c == label) {
            (c.clone(), *n)
        } else if !is_self_ref
            && field.reference_table().is_some_and(|table| {
                !crate::generate::model::model_file_exists(project_root, &table, base)
            })
        {
            // The target model isn't discoverable (not yet generated, unparseable, or a
            // single-file `models.rs`), so the label can't be validated: trust it as a non-null
            // `String`. The select path excludes missing targets, so only other callers reach
            // this. A self-reference is always discoverable through `own_fields`.
            (label.clone(), false)
        } else {
            // The model is discoverable but `{label}` names no string column. Selecting it as a
            // `String` would not compile in the generated app, so fall back to the heuristic;
            // `execute` warns that the label was ignored.
            heuristic()?
        }
    } else {
        heuristic()?
    };
    Some(ReferenceDisplay {
        column,
        column_nullable,
    })
}

/// Render the form inputs for a scaffold's `--live-validation` new/edit/
/// re-render views through the shipped, changeset-aware `autumn_web::form`
/// helpers (issue #1124). Standard scaffolds render through a single
/// `form_for` call instead (issue #1135, see [`render_form_for_helper`]);
/// this per-field path survives only for `--live-validation`, whose htmx
/// inline-validation inputs (`text_input_htmx`) have no `FieldControl`
/// equivalent.
///
/// Every helper reads its value and any inline errors from the
/// `Changeset<{Pascal}Form>` bound to `changeset_var` in the calling handler,
/// so preserved input and per-field error messages (`aria-invalid` +
/// `role="alert"`) come for free — and the identical markup is emitted by
/// `new_form`, `edit_form`, and both 422 re-render branches. `FieldKind` maps to
/// the matching helper (`text_input`, `number_input`, `datetime_input`,
/// `checkbox_input`, `select_input`). DSL-constrained text/textarea fields, the
/// `belongs_to` parent `<select>`, and attachments route through the typed
/// accessible `a11y::TextField`/`TextArea`/`Select`/`FileField` primitives
/// (issues #1750/#1951), so the inline-validation controls keep the
/// compile-time label obligation; a file input still can't be repopulated
/// (browser security).
#[allow(clippy::too_many_lines)]
pub(super) fn render_changeset_form_inputs(
    fields: &[Field],
    changeset_var: &str,
    live_validation: bool,
    validated: &[&str],
    reference_selects: &[&Field],
) -> String {
    use std::fmt::Write as _;
    let cv = changeset_var;
    // References that render an in-form `<select>` (#1750). A missing-target reference has no
    // option loader, so it keeps the derived control.
    let reference_select_names: BTreeSet<&str> =
        reference_selects.iter().map(|f| f.name.as_str()).collect();
    let mut out = String::with_capacity(fields.len() * 150);
    for f in fields {
        let name = &f.name;
        let label = humanize_label(name);
        // A DSL-constrained field (#1388) carries HTML5 attributes the `autumn_web::form` helpers
        // can't express, so it renders as raw markup, matching the standard path (#1750).
        let constraint = html5_constraint_spec(f);
        let line = if f.kind.is_rich_text() {
            // The same Markdown editor with htmx live preview as the standard path (#1255). No
            // inline-validation htmx: the wrapper's `hx-post` already drives the preview.
            //
            // `.as_ref()` because the handler owns an `Option<SubmitFormField>`; two rich-text
            // columns would otherwise use a moved value.
            let helper = if f.nullable {
                "rich_text_area_htmx_with_token_field"
            } else {
                "required_rich_text_area_htmx_with_token_field"
            };
            format!(
                "(autumn_web::form::{helper}(&{cv}, \"{name}\", \
                 \"{label}\", &paths::preview_{name}(), \
                 submit_field.as_ref().map_or(\"_submit_token\", |f| f.0.as_str())))"
            )
        } else if f.kind.is_reference() && reference_select_names.contains(name.as_str()) {
            // belongs_to parent dropdown (#1146, #1750).
            render_live_reference_select(f, cv)
        } else if let (true, Some((input_type, _attrs))) = (
            matches!(
                f.kind,
                FieldKind::I32 | FieldKind::I64 | FieldKind::F32 | FieldKind::F64
            ),
            &constraint,
        ) {
            // Numerics don't take the htmx inline-validation path, so no `validate_url`.
            render_live_constrained_field(f, cv, input_type, None)
        } else if f.kind.is_attachment() {
            // A plain file input (#1236). The form is `multipart/form-data`. A file input cannot be
            // repopulated, so an edit that does not re-upload keeps the current attachment because
            // the handler binds `streamed.or(current)`. Attachments never take the inline-validation
            // path.
            format!("(autumn_web::a11y::FileField::new(\"{name}\").label(\"{label}\"))")
        } else {
            // Non-nullable fields use the `required_*` helpers (`required` +
            // `aria-required="true"`); a nullable field may be left blank.
            match (f.kind, f.nullable) {
                (FieldKind::Bool, false) => {
                    format!("(autumn_web::form::checkbox_input(&{cv}, \"{name}\", \"{label}\"))")
                }
                // A checkbox can't distinguish "leave false" from "set null", so
                // a nullable bool renders a 3-option select keeping NULL reachable.
                (FieldKind::Bool, true) => format!(
                    "(autumn_web::form::select_input(&{cv}, \"{name}\", \"{label}\", \
                     &[(\"\", \"— Unset —\"), (\"true\", \"Yes\"), (\"false\", \"No\")]))"
                ),
                (FieldKind::I32 | FieldKind::I64, false) => format!(
                    "(autumn_web::form::required_number_input(&{cv}, \"{name}\", \"{label}\", Some(\"1\")))"
                ),
                (FieldKind::I32 | FieldKind::I64, true) => format!(
                    "(autumn_web::form::number_input(&{cv}, \"{name}\", \"{label}\", Some(\"1\")))"
                ),
                (FieldKind::F32 | FieldKind::F64, false) => format!(
                    "(autumn_web::form::required_number_input(&{cv}, \"{name}\", \"{label}\", Some(\"any\")))"
                ),
                (FieldKind::F32 | FieldKind::F64, true) => format!(
                    "(autumn_web::form::number_input(&{cv}, \"{name}\", \"{label}\", Some(\"any\")))"
                ),
                // `step` matches the column's scale, so browser validation agrees with what the
                // SQL column stores.
                (FieldKind::Decimal { scale, .. }, false) => format!(
                    "(autumn_web::form::required_number_input(&{cv}, \"{name}\", \"{label}\", Some(\"{step}\")))",
                    step = decimal_step(scale)
                ),
                (FieldKind::Decimal { scale, .. }, true) => format!(
                    "(autumn_web::form::number_input(&{cv}, \"{name}\", \"{label}\", Some(\"{step}\")))",
                    step = decimal_step(scale)
                ),
                (FieldKind::NaiveDateTime | FieldKind::DateTime, false) => format!(
                    "(autumn_web::form::required_datetime_input(&{cv}, \"{name}\", \"{label}\"))"
                ),
                (FieldKind::NaiveDateTime | FieldKind::DateTime, true) => {
                    format!("(autumn_web::form::datetime_input(&{cv}, \"{name}\", \"{label}\"))")
                }
                // Issue #3405: the native time, phone and color controls.
                (FieldKind::Time, false) => format!(
                    "(autumn_web::form::required_time_input(&{cv}, \"{name}\", \"{label}\"))"
                ),
                (FieldKind::Time, true) => {
                    format!("(autumn_web::form::time_input(&{cv}, \"{name}\", \"{label}\"))")
                }
                (FieldKind::Date, false) => format!(
                    "(autumn_web::form::required_date_input(&{cv}, \"{name}\", \"{label}\"))"
                ),
                (FieldKind::Date, true) => {
                    format!("(autumn_web::form::date_input(&{cv}, \"{name}\", \"{label}\"))")
                }
                (FieldKind::String, nullable) if f.constraints.widget.is_some() => {
                    match (f.constraints.widget, nullable) {
                        (Some(StringWidget::Color), _) => format!(
                            "(autumn_web::form::color_input(&{cv}, \"{name}\", \"{label}\"))"
                        ),
                        (_, false) => format!(
                            "(autumn_web::form::required_tel_input(&{cv}, \"{name}\", \"{label}\"))"
                        ),
                        (_, true) => {
                            format!("(autumn_web::form::tel_input(&{cv}, \"{name}\", \"{label}\"))")
                        }
                    }
                }
                // A real `<textarea>` (#1341). There is no required textarea helper, so both
                // nullabilities share one call; `into_new`'s JSON parse still 400s a blank value.
                (FieldKind::Json, _) => {
                    format!("(autumn_web::form::textarea_input(&{cv}, \"{name}\", \"{label}\"))")
                }
                (FieldKind::Enum, _) => {
                    let placeholder = if f.nullable {
                        "— Unset —"
                    } else {
                        "— Select —"
                    };
                    let mut options = format!("(\"\", \"{placeholder}\")");
                    for v in &f.variants {
                        let vlabel = humanize_label(v);
                        let _ = write!(options, ", (\"{v}\", \"{vlabel}\")");
                    }
                    let helper = if f.nullable {
                        "select_input"
                    } else {
                        "required_select_input"
                    };
                    format!(
                        "(autumn_web::form::{helper}(&{cv}, \"{name}\", \"{label}\", &[{options}]))"
                    )
                }
                _ => {
                    // String / Text / Uuid / references render a text input. A validated field
                    // under `--live-validation` gets the htmx variant; a non-nullable one keeps
                    // `required` so a rule that permits "" (a max-only `length`) still has a
                    // client-side guard.
                    let validated_htmx = live_validation && validated.contains(&name.as_str());
                    if let Some((input_type, _attrs)) = &constraint {
                        // A DSL-constrained `String`/`Text` field (#1750) carries the #1388
                        // HTML5 attributes the helpers cannot express, so it uses the typed a11y
                        // primitives like the standard path (#1951), with htmx wiring through
                        // `.hx()` under live validation.
                        let validate_url =
                            validated_htmx.then(|| format!("paths::validate_{name}()"));
                        render_live_constrained_field(f, cv, input_type, validate_url.as_deref())
                    } else if validated_htmx {
                        let helper = if f.nullable {
                            "text_input_htmx"
                        } else {
                            "required_text_input_htmx"
                        };
                        format!(
                            "(autumn_web::form::{helper}(&{cv}, \"{name}\", \"{label}\", \
                             &paths::validate_{name}()))"
                        )
                    } else if f.nullable {
                        format!("(autumn_web::form::text_input(&{cv}, \"{name}\", \"{label}\"))")
                    } else {
                        format!(
                            "(autumn_web::form::required_text_input(&{cv}, \"{name}\", \"{label}\"))"
                        )
                    }
                }
            }
        };
        let _ = writeln!(out, "            {line}");
    }
    out
}

/// A decimal literal at the given `scale`, formed from a single trailing
/// significant `digit` (1-9) — e.g. `decimal_literal_at_scale(2, 1)` ==
/// `"0.01"`, `decimal_literal_at_scale(0, 2)` == `"2"`. The magnitude never
/// exceeds `9 * 10^-scale` (well under `1` for any `scale >= 1`, and under
/// `10` for `scale == 0`), so the result fits any valid
/// `decimal{precision,scale}` column (the DSL enforces `1 <= precision` and
/// `scale <= precision`) regardless of how tight `precision` is — used both
/// for the `<input step="...">` attribute ([`decimal_step`]) and the SQL
/// sample/duplicate literals the enum-rejection/unique-violation smoke-test
/// generators splice in below ([`sql_sample_literal`], [`unique_sample_literal`],
/// [`unique_sample_literal_variant`]), where a fixed literal like `"1.0"`
/// would overflow a tightly-scaled column such as `decimal{1,1}`.
///
/// [`sql_sample_literal`]: super::smoke_data::sql_sample_literal
/// [`unique_sample_literal`]: super::smoke_data::unique_sample_literal
/// [`unique_sample_literal_variant`]: super::smoke_data::unique_sample_literal_variant
pub(super) fn decimal_literal_at_scale(scale: u32, digit: u32) -> String {
    if scale == 0 {
        digit.to_string()
    } else {
        format!("0.{}{digit}", "0".repeat(scale as usize - 1))
    }
}

/// The HTML `step` attribute value for a `decimal{precision,scale}` field,
/// derived from its declared `scale` — `0` steps by whole numbers, `2`
/// produces `"0.01"`, matching the column's actual smallest representable
/// increment (unlike float fields, whose `step="any"` accepts any input).
pub(super) fn decimal_step(scale: u32) -> String {
    decimal_literal_at_scale(scale, 1)
}

/// The HTML5 `<input>` type and constraint-attribute string a field's DSL
/// constraint modifiers (issue #1388) render to, or `None` when the field has
/// no HTML5 fan-out (so the derived `FieldControl` already renders it right).
///
/// `String`/`Text`: `min`/`max` -> `minlength`/`maxlength`, `email` ->
/// `type="email"`, `url` -> `type="url"`. Numeric: `min`/`max` -> `min`/`max`
/// on a `type="number"` input, and float (`f32`/`f64`) fields also carry
/// `step="any"` so fractional input isn't rejected client-side. Returned
/// attribute string is space-prefixed and ready to splice straight into the
/// generated maud `input`.
/// A single HTML5 validation constraint derived from a field's DSL modifiers
/// (issue #1388). One structured source of truth so the same constraint data
/// can be rendered either as raw `<input>`/`<textarea>` attributes (the
/// still-raw textarea and live-validation paths) or as typed
/// `autumn_web::a11y::TextField` builder calls (the routed `form_for` input
/// path, #1706).
pub(super) enum Html5Constraint {
    MinLength(String),
    MaxLength(String),
    Min(String),
    Max(String),
    StepAny,
}

impl Html5Constraint {
    /// The raw, space-prefixed attribute form (e.g. ` minlength="3"`).
    fn attr(&self) -> String {
        match self {
            Self::MinLength(v) => format!(" minlength=\"{v}\""),
            Self::MaxLength(v) => format!(" maxlength=\"{v}\""),
            Self::Min(v) => format!(" min=\"{v}\""),
            Self::Max(v) => format!(" max=\"{v}\""),
            Self::StepAny => " step=\"any\"".to_owned(),
        }
    }

    /// The typed `a11y::TextField` builder-call form (e.g. `.minlength(3u32)`).
    fn builder_call(&self) -> String {
        match self {
            Self::MinLength(v) => format!(".minlength({v}u32)"),
            Self::MaxLength(v) => format!(".maxlength({v}u32)"),
            Self::Min(v) => format!(".min(\"{v}\")"),
            Self::Max(v) => format!(".max(\"{v}\")"),
            Self::StepAny => ".step(\"any\")".to_owned(),
        }
    }
}

/// The input `type` plus the structured HTML5 constraints a DSL-constrained
/// (issue #1388) `String`/`Text`/numeric field needs over its derived control.
/// Returns `None` when the field carries nothing the derived `FieldControl`
/// can't already express (a plain `text`/`number` with no constraints), so it
/// stays in the derived render rather than being needlessly excised.
pub(super) fn html5_constraint_parts(
    field: &Field,
) -> Option<(&'static str, Vec<Html5Constraint>)> {
    let c = &field.constraints;
    let mut parts = Vec::new();
    let input_type = match field.kind {
        FieldKind::String | FieldKind::Text => {
            if let Some(min) = &c.min {
                parts.push(Html5Constraint::MinLength(min.clone()));
            }
            if let Some(max) = &c.max {
                parts.push(Html5Constraint::MaxLength(max.clone()));
            }
            if c.email {
                "email"
            } else if c.url {
                "url"
            } else {
                "text"
            }
        }
        FieldKind::I32 | FieldKind::I64 => {
            if let Some(min) = &c.min {
                parts.push(Html5Constraint::Min(min.clone()));
            }
            if let Some(max) = &c.max {
                parts.push(Html5Constraint::Max(max.clone()));
            }
            "number"
        }
        FieldKind::F32 | FieldKind::F64 => {
            if let Some(min) = &c.min {
                parts.push(Html5Constraint::Min(min.clone()));
            }
            if let Some(max) = &c.max {
                parts.push(Html5Constraint::Max(max.clone()));
            }
            // Keep `step="any"` like the unconstrained float control: without it browsers
            // default to `step="1"` and reject `0.5`, which the server accepts (#1388). Only when
            // constrained, so an unconstrained float stays in the derived render.
            if !parts.is_empty() {
                parts.push(Html5Constraint::StepAny);
            }
            "number"
        }
        _ => return None,
    };
    // A plain `text`/`number` with no constraint attributes is what `form_for` already
    // renders; excising and re-appending it would only reorder the field.
    if parts.is_empty() && input_type != "email" && input_type != "url" {
        return None;
    }
    Some((input_type, parts))
}

/// The input `type` plus the raw, space-prefixed HTML5 attribute string (e.g.
/// ` minlength="3" maxlength="120"`) for the still-raw textarea and
/// live-validation render paths. Formats [`html5_constraint_parts`].
pub(super) fn html5_constraint_spec(field: &Field) -> Option<(&'static str, String)> {
    let (input_type, parts) = html5_constraint_parts(field)?;
    let attrs = parts.iter().map(Html5Constraint::attr).collect::<String>();
    Some((input_type, attrs))
}

/// The input `type` plus the typed `autumn_web::a11y::TextField` builder-call
/// string (e.g. `.minlength(3u32).maxlength(120u32)`) for the routed `form_for`
/// input path (#1706). Formats [`html5_constraint_parts`].
pub(super) fn html5_constraint_builder_calls(field: &Field) -> Option<(&'static str, String)> {
    let (input_type, parts) = html5_constraint_parts(field)?;
    let calls = parts
        .iter()
        .map(Html5Constraint::builder_call)
        .collect::<String>();
    Some((input_type, calls))
}

/// Render the maud markup for a DSL-constrained (issue #1388)
/// `String`/`Text`/numeric field in the `--live-validation` per-field path
/// (issue #1750).
///
/// The control is routed through the typed accessible `a11y::TextField` /
/// `a11y::TextArea` primitives (issue #1951): the raw wrapper `<div>` and the
/// inline-error `<div>` skeleton stay as maud lines (mirroring the shipped
/// `autumn_web::form::*` helpers and the standard `form_for` path's
/// `.exclude()` + `.append()` output), but the labelled control itself is a
/// primitive builder chain, so the inline-validation field keeps the
/// compile-time label obligation instead of dropping to raw markup. The
/// `input_type` override and the HTML5 constraints
/// (`minlength`/`maxlength`/`min`/`max`/`step`) become typed builder calls from
/// the same [`html5_constraint_builder_calls`] source the standard path uses.
///
/// When `validate_url` is `Some`, the htmx inline-validation wiring is threaded
/// on too — the `data-autumn-field-wrapper` swap marker stays a raw attribute
/// on the wrapper `<div>`, and the control carries the
/// `hx-post`/`hx-trigger`/`hx-target`/`hx-swap`/`hx-include` +
/// `hx-params="not _submit_token"` attributes via the primitive's `.hx()`
/// escape hatch. The `hx-params` filter keeps the inline-validation POST (which
/// `hx-include`s the whole form) from carrying the one-time `_submit_token`, so
/// validation never consumes the token the real create/update submit needs
/// (issue #1360). Shared by [`render_changeset_form_inputs`] and the
/// inline-validate handlers so the initially-rendered field and the
/// htmx-swapped fragment are byte-identical.
pub(super) fn render_live_constrained_field(
    field: &Field,
    changeset_var: &str,
    input_type: &str,
    // Rust source for the inline-validation URL, e.g. `paths::validate_{field}()` (#1133).
    validate_url: Option<&str>,
) -> String {
    let name = &field.name;
    let label = humanize_label(name);
    let cv = changeset_var;
    // Built from the same source as the standard `form_for` path, so the two can't drift.
    let constraint_builders = html5_constraint_builder_calls(field)
        .map(|(_, calls)| calls)
        .unwrap_or_default();
    let required_builders = if field.nullable {
        ""
    } else {
        ".required().aria_required()"
    };
    // A constrained `Text` column renders a `<textarea>`, like the derived control. A
    // `text{email}`/`text{url}` field keeps an `<input>`: a textarea can't carry those types.
    let is_textarea = matches!(field.kind, FieldKind::Text) && input_type == "text";
    // The swap-target marker is a raw attribute on the wrapper `<div>`; the control carries the
    // htmx attributes through `.hx()` (#1951).
    let (wrapper_marker, hx_builders) = validate_url.map_or_else(
        || (String::new(), String::new()),
        |url| {
            (
                format!(" data-autumn-field-wrapper=\"{name}\""),
                format!(
                    "\n                    .hx(\"post\", {url})\n                    \
                     .hx(\"trigger\", \"change\")\n                    \
                     .hx(\"target\", \"closest [data-autumn-field-wrapper]\")\n                    \
                     .hx(\"swap\", \"outerHTML\")\n                    \
                     .hx(\"include\", \"closest form\")\n                    \
                     .hx(\"params\", \"not _submit_token\")"
                ),
            )
        },
    );
    let errors_tail = format!(
        "\n                @if !errors.is_empty() {{\n                    \
         div id=\"{name}-error\" role=\"alert\" class=\"autumn-field__errors\" {{\n                        \
         @for error in errors {{ p class=\"autumn-field__error\" {{ (error) }} }}\n                    \
         }}\n                \
         }}\n            \
         }}"
    );
    if is_textarea {
        format!(
            "div id=\"{name}-field\" class=\"autumn-field\"{wrapper_marker} {{\n                \
             @let errors = {cv}.errors_for(\"{name}\");\n                \
             (autumn_web::a11y::TextArea::new(\"{name}\")\n                    \
             .label(\"{label}\")\n                    \
             .label_class(\"autumn-field__label\")\n                    \
             .value({cv}.field_value(\"{name}\").unwrap_or_default())\n                    \
             {constraint_builders}{required_builders}\n                    \
             .class(if errors.is_empty() {{ \"autumn-field__input\" }} else {{ \"autumn-field__input autumn-field__input--invalid\" }})\n                    \
             .aria_invalid(!errors.is_empty())\n                    \
             .described_by(if errors.is_empty() {{ \"\" }} else {{ \"{name}-error\" }}){hx_builders}){errors_tail}"
        )
    } else {
        format!(
            "div id=\"{name}-field\" class=\"autumn-field\"{wrapper_marker} {{\n                \
             @let errors = {cv}.errors_for(\"{name}\");\n                \
             (autumn_web::a11y::TextField::new(\"{name}\")\n                    \
             .label(\"{label}\")\n                    \
             .label_class(\"autumn-field__label\")\n                    \
             .input_type(\"{input_type}\")\n                    \
             .value({cv}.field_value(\"{name}\").unwrap_or_default())\n                    \
             {constraint_builders}{required_builders}\n                    \
             .class(if errors.is_empty() {{ \"autumn-field__input\" }} else {{ \"autumn-field__input autumn-field__input--invalid\" }})\n                    \
             .aria_invalid(!errors.is_empty())\n                    \
             .described_by(if errors.is_empty() {{ \"\" }} else {{ \"{name}-error\" }}){hx_builders}){errors_tail}"
        )
    }
}

/// Render the maud markup for a `belongs_to` parent `<select>` in the
/// `--live-validation` per-field path (issue #1750). The standard path renders
/// this through a `form_for` `FieldControl::Select` override, but the per-field
/// path has no `form_for`, so it routes the control through the typed
/// accessible `a11y::Select` primitive (issue #1951) — the raw wrapper `<div>`
/// and inline-error `<div>` skeleton stay as maud lines, while the labelled
/// `<select>` is a primitive builder chain populated at request time from the
/// `{name}_options` loader (a `Vec<(String, String)>` of id/display pairs). A
/// blank placeholder plus `selected_value` driven by the changeset value keeps
/// the chosen parent through a 422 re-render. The `{name}_options` binding is
/// loaded into scope by the calling handler. (There is no htmx wiring here — the
/// `belongs_to` select carries no inline-validation attributes.)
pub(super) fn render_live_reference_select(field: &Field, changeset_var: &str) -> String {
    let name = &field.name;
    let label = humanize_label(name);
    let cv = changeset_var;
    let placeholder = if field.nullable {
        "— Unset —"
    } else {
        "— Select —"
    };
    let required_builders = if field.nullable {
        ""
    } else {
        ".required().aria_required()"
    };
    format!(
        "div id=\"{name}-field\" class=\"autumn-field\" {{\n                \
         @let errors = {cv}.errors_for(\"{name}\");\n                \
         (autumn_web::a11y::Select::new(\"{name}\")\n                    \
         .label(\"{label}\")\n                    \
         .label_class(\"autumn-field__label\")\n                    \
         {required_builders}\n                    \
         .class(if errors.is_empty() {{ \"autumn-field__input\" }} else {{ \"autumn-field__input autumn-field__input--invalid\" }})\n                    \
         .aria_invalid(!errors.is_empty())\n                    \
         .described_by(if errors.is_empty() {{ \"\" }} else {{ \"{name}-error\" }})\n                    \
         .option(\"\", \"{placeholder}\")\n                    \
         .options({name}_options.iter().map(|(opt_value, opt_label)| autumn_web::a11y::SelectOption::new(opt_value.as_str(), opt_label.as_str())))\n                    \
         .selected_value({cv}.field_value(\"{name}\").unwrap_or_default()))\n                \
         @if !errors.is_empty() {{\n                    \
         div id=\"{name}-error\" role=\"alert\" class=\"autumn-field__errors\" {{\n                        \
         @for error in errors {{ p class=\"autumn-field__error\" {{ (error) }} }}\n                    \
         }}\n                \
         }}\n            \
         }}"
    )
}

/// Produce the cell-body expression for a `data_table` column closure.
///
/// Every arm must evaluate to a type that implements `maud::Render` (`&str`,
/// `String`, `Cow<str>`, integers). `bool`, `Option<T>`, jiff types, `Uuid`,
/// `Vec<u8>`, and `Blob` do NOT implement `Render` in maud 0.27, so we always
/// coerce via `to_string()` / `unwrap_or_default()`.
pub(super) fn cell_value_expr(field: &Field) -> String {
    let name = &field.name;
    match (field.nullable, field.kind) {
        // Always `Option<Blob>`: show presence only.
        (_, FieldKind::Attachment) => {
            format!("if row.{name}.is_some() {{ \"attachment\" }} else {{ \"—\" }}")
        }
        (true, FieldKind::Bytea) => {
            format!(
                "row.{name}.as_ref().map(|v| String::from_utf8_lossy(v).to_string()).unwrap_or_default()"
            )
        }
        // `RichText` shows its escaped Markdown source here; the rendered form is on the show
        // page.
        (true, FieldKind::String | FieldKind::Text | FieldKind::RichText) => {
            format!("row.{name}.as_deref().unwrap_or_default()")
        }
        (true, _) => format!("row.{name}.as_ref().map(ToString::to_string).unwrap_or_default()"),
        // Lossy is fine: the index and show views only display.
        (false, FieldKind::Bytea) => format!("String::from_utf8_lossy(&row.{name})"),
        (false, FieldKind::String | FieldKind::Text | FieldKind::RichText) => {
            format!("&row.{name}")
        }
        (false, FieldKind::I32 | FieldKind::I64 | FieldKind::F32 | FieldKind::F64) => {
            format!("row.{name}")
        }
        // Bool, Uuid and jiff types have no maud `Render` impl; go through `Display`.
        (false, _) => format!("row.{name}.to_string()"),
    }
}
