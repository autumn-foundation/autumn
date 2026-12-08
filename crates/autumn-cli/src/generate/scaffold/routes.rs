//! Render the HTML route handlers file of a scaffolded resource.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use autumn_web::config::DatabaseBackend;

use crate::generate::dsl::{Field, FieldKind, IdType};
use crate::generate::naming::humanize_label;
use crate::generate::scaffold_i18n;

use super::changeset::{
    insert_record_expr, is_constrained_required_numeric, render_changeset_build,
    render_nullable_field_match, render_update_columns,
};
use super::columns::{
    render_columns_vec, render_index_reference_label_loads, render_show_property_label_binds,
    render_show_property_rows, render_show_reference_label_loads,
    render_show_transition_label_binds, title_case,
};
use super::csv::{
    BYTEA_HEX_FROM_FN, BYTEA_HEX_TO_FN, csv_kind_is_text, render_csv_import_section,
    render_csv_schema_impl,
};
use super::form::render_model_form;
use super::views::{
    ATTACHMENT_URL_TTL_SECS, ReferenceDisplay, has_attachment_fields, html5_constraint_spec,
    render_changeset_form_inputs, render_form_for_helper, render_form_model_impl,
    render_live_constrained_field, render_nested_section, render_reference_option_loaders,
    render_unique_constraints_const, render_update_changeset_expr, resolve_reference_display,
    rich_text_fields, wrap_form_bodies,
};

/// The extractor's LOCAL BINDING name for a slug-keyed route (issue #1260) —
/// deliberately fixed and `__`-prefixed (matching this file's other
/// internal-only identifiers, e.g. `__parse_result`), NOT the DSL field name.
/// A field literally named `db`/`flash`/`body`/`csrf`/`session`/etc. is a
/// valid declaration (`db:slug{from:title}`), and destructuring straight to
/// that name would collide with the handler's own same-named extractor
/// parameter — a real "duplicate binding" compile error a review caught. The
/// actual field name is still used for the schema column and the URL
/// placeholder segment — only the Rust-local binding is renamed.
pub(super) const ROUTE_KEY_BINDING: &str = "__route_key";

#[allow(
    clippy::too_many_lines,
    reason = "This is a single template — splitting it produces less readable output, \
              not more. The whole point is one place that prints one file."
)]
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub(super) fn render_routes_file(
    project_root: &Path,
    pascal_name: &str,
    snake_name: &str,
    plural: &str,
    fields: &[Field],
    all_fields: &[Field],
    sharded: bool,
    soft_delete: bool,
    id_type: IdType,
    live: bool,
    live_validation: bool,
    validations: &BTreeMap<String, Vec<String>>,
    missing_reference_targets: &BTreeSet<String>,
    authorize: bool,
    owner: Option<&str>,
    searchable: &[String],
    // Issue #1323: `Some` only under `--belongs-to`, which adds the nested read/create
    // routes and the `children_section` the parent's `show` view renders.
    nesting: Option<&crate::generate::nested::Nesting>,
    // Issue #1393: `--import`. The import decodes rows against the export's `CsvSchema`, so
    // `import_enabled` below also requires `export_enabled`.
    import: bool,
    // Issue #1349: every user-facing view string passes through here. Without `--i18n` it
    // returns each caller's literal expression verbatim.
    labels: &scaffold_i18n::ViewLabels,
    // Selects the form field Rust types, which differ for `Uuid`/`Decimal` on
    // SQLite (issue #1924).
    backend: DatabaseBackend,
    // `--schema-org`: the `json_ld` function the show view renders, or `None`. `None` keeps
    // the routes file byte-for-byte unchanged.
    json_ld_fn: Option<&str>,
) -> String {
    let id_rust = id_type.rust_type();
    // Issue #1349: with `--i18n`, view handlers take `Locale` so `t!` has a `locale`. It goes
    // first: axum requires the body-consuming extractor (`Bytes`, `Multipart`) to be last.
    let locale_param = if labels.enabled() {
        "locale: Locale,\n    "
    } else {
        ""
    };
    // Same, for handlers whose parameters are written on one line.
    let locale_param_inline = if labels.enabled() {
        "locale: Locale, "
    } else {
        ""
    };
    // Empty splice points the handler and form templates still reference.
    let resource_bind = String::new();
    let resource_bind_form = String::new();
    // Page chrome shared by every index variant and the form views, computed once.
    let index_title = labels.lit_ref(
        &format!("{snake_name}.index.title"),
        &format!("{pascal_name} index"),
    );
    let index_heading = labels.markup(
        &format!("{snake_name}.name.plural"),
        &format!("{pascal_name}s"),
    );
    // "New {Model}" is a per-resource key, not a shared pattern with the noun as a Fluent
    // argument: the adjective must agree with the noun (French *Nouveau*/*Nouvelle*, German
    // *Neuer*/*Neue*/*Neues*), which a translator of `New { $resource }` cannot see.
    // `{ $id }` is fine to interpolate: a number has no gender.
    let new_link_text = labels.lit(&format!("{snake_name}.new"), &format!("New {pascal_name}"));
    let new_link_markup =
        labels.markup(&format!("{snake_name}.new"), &format!("New {pascal_name}"));
    let back_to_list = labels.lit("common.back", "Back to list");
    let back_to_list_markup = labels.markup("common.back", "Back to list");
    let edit_link_text = labels.lit("common.edit", "Edit");
    // Create/edit form chrome. The title reuses the per-resource `{snake}.new` key.
    let new_title = labels.lit_ref(&format!("{snake_name}.new"), &format!("New {pascal_name}"));
    let new_heading = labels.markup(&format!("{snake_name}.new"), &format!("New {pascal_name}"));
    let create_button = labels.lit("common.create", "Create");
    let create_button_ref = labels.lit_ref("common.create", "Create");
    let save_button = labels.lit("common.save", "Save");
    let save_button_ref = labels.lit_ref("common.save", "Save");
    // The shared `{snake}_form_for` helper renders the labels, so it needs the locale too.
    let form_for_locale_arg = if labels.enabled() {
        "locale.clone(), "
    } else {
        ""
    };
    // The routes module imports explicitly (no `prelude::*`).
    let i18n_imports = if labels.enabled() {
        "use autumn_web::i18n::Locale;\nuse autumn_web::t;\n"
    } else {
        ""
    };
    // Used by the JSON-field `into_new` arms. The project has no direct `serde_json`
    // dependency, and an unused import would warn.
    let has_json_field = fields.iter().any(|f| f.kind == FieldKind::Json);
    let serde_json_import = if has_json_field {
        "use autumn_web::reexports::serde_json;\n"
    } else {
        ""
    };
    // `DataTableConfig::new` borrows only for the `data_table(...)` call, so an inline
    // `&t!(…)` needs no binding.
    let index_empty = labels.lit_ref(
        &format!("{snake_name}.index.empty"),
        &format!("No {plural} yet."),
    );
    // Registered only when rendered: `autumn i18n check` reports an unreferenced key.
    let (search_empty, search_box_placeholder) = if searchable.is_empty() {
        (String::new(), String::new())
    } else {
        (
            labels.lit_ref(
                &format!("{snake_name}.search.empty"),
                &format!("No {plural} found."),
            ),
            labels.lit_ref(
                &format!("{snake_name}.search.placeholder"),
                &format!("Search {pascal_name}s…"),
            ),
        )
    };
    // Delete goes through the framework's server-rendered confirm dialog. An inline
    // `onclick="return confirm(..)"` is blocked by the default CSP (`script-src 'self'`,
    // no `'unsafe-inline'`), so the form would submit with no prompt at all.
    // `confirm_action` renders a `<dialog>` that `autumn-widgets.js` (loaded by the
    // generated layout) or the native `command` API opens, plus a `<noscript>` submit.
    // The prompt is rendered as HTML text, so a translation needs no JavaScript escaping.
    let delete_title_key = format!("{snake_name}.delete.confirm");
    let delete_title_ftl = format!("Delete this {pascal_name}?");
    let delete_trigger = labels.lit_ref("common.delete", "Delete");
    let (delete_confirm_binds, delete_title_arg, delete_cancel) = if labels.enabled() {
        (
            format!(
                "@let delete_title = {};\n        @let delete_cancel = {};\n        ",
                labels.lit(&delete_title_key, &delete_title_ftl),
                labels.lit("common.cancel", "Cancel"),
            ),
            "&delete_title".to_owned(),
            ".cancel_label(&delete_cancel)",
        )
    } else {
        (String::new(), format!("\"{delete_title_ftl}\""), "")
    };
    let delete_control = |id_expr: &str| {
        format!(
            "{delete_confirm_binds}@let delete_confirm = autumn_web::widgets::ConfirmActionConfig::new().title({delete_title_arg}){delete_cancel};\n        \
             @let delete_confirm = match csrf_field.as_ref() {{ Some(field) => delete_confirm.csrf_field(field.0.as_str()), None => delete_confirm }};\n        \
             (autumn_web::widgets::confirm_action(\"delete-{snake_name}\", {delete_trigger}, &paths::delete({id_expr}), autumn_web::reexports::http::Method::POST, csrf.as_ref().map(|token| token.token()).unwrap_or_default(), &delete_confirm))\n"
        )
    };
    // `--searchable` only, so no unreferenced key is registered. One key serves the `<h1>`,
    // the `<title>` and the search input's label.
    let (search_title, search_heading, search_box_label) = if searchable.is_empty() {
        (String::new(), String::new(), String::new())
    } else {
        (
            labels.lit_ref(
                &format!("{snake_name}.search.title"),
                &format!("Search {pascal_name}s"),
            ),
            labels.markup(
                &format!("{snake_name}.search.title"),
                &format!("Search {pascal_name}s"),
            ),
            labels.lit_ref(
                &format!("{snake_name}.search.title"),
                &format!("Search {pascal_name}s"),
            ),
        )
    };
    // #1260: a `slug` field keys `show`, `edit`, `update` and `delete`, and their links, off
    // the slug instead of `id`. `plan_scaffold_with_options_impl` refuses a slug with
    // `--live`, `--live-validation`, `--sharded`, an attachment or a `:states(...)` field,
    // so those branches below never see a slug.
    let slug_field: Option<&Field> = fields.iter().find(|f| f.kind.is_slug());
    let route_key_field: Option<&str> = slug_field.map(|f| f.name.as_str());
    // The route-key parameter of the `show`/`edit`/`update`/`delete` handlers.
    let id_param_decl: String = route_key_field.map_or_else(
        || format!("id: Path<{id_rust}>"),
        |_| format!("Path({ROUTE_KEY_BINDING}): Path<String>"),
    );
    let id_url_segment: &str = route_key_field.unwrap_or("id");
    // The row lookup, without the leading dot (the template has it).
    let find_expr: String = route_key_field.map_or_else(
        || "find(*id)".to_owned(),
        |f| format!("filter({plural}::{f}.eq(&{ROUTE_KEY_BINDING}))"),
    );
    // Identifies the loaded row in `paths::*` calls and error messages.
    let id_value_expr: String =
        route_key_field.map_or_else(|| "*id".to_owned(), |_| format!("&{ROUTE_KEY_BINDING}"));
    // Same, read from a loaded `row`. Borrowed: a slug is a non-`Copy` `String`, and moving
    // it out would depend on this being the last use of `row`.
    let route_key_display_expr: String =
        route_key_field.map_or_else(|| "row.id".to_owned(), |f| format!("&row.{f}"));
    // Issue #1349: "{Model} #{key}" interpolates the key so a translation can place it.
    let show_title_key = format!("{snake_name}.show.title");
    let show_title_ftl = format!("{pascal_name} #{{ $id }}");
    let show_id_arg = format!("&({route_key_display_expr}).to_string()");
    let show_title = labels.expr_ref(
        &show_title_key,
        &show_title_ftl,
        &format!("&format!(\"{pascal_name} #{{}}\", {route_key_display_expr})"),
        &[("id", &show_id_arg)],
    );
    let show_heading = labels.markup_expr(
        &show_title_key,
        &show_title_ftl,
        &format!("\"{pascal_name} #\" ({route_key_display_expr})"),
        &[("id", &show_id_arg)],
    );
    // The `:states(...)` variant's `show_view` helper is always `id`-keyed: a slug and a
    // state machine are refused together.
    let show_view_title = labels.expr_ref(
        &show_title_key,
        &show_title_ftl,
        &format!("&format!(\"{pascal_name} #{{}}\", row.id)"),
        &[("id", "&row.id.to_string()")],
    );
    let show_view_heading = labels.markup_expr(
        &show_title_key,
        &show_title_ftl,
        &format!("\"{pascal_name} #\" (row.id)"),
        &[("id", "&row.id.to_string()")],
    );
    // The edit form's title/heading. The standard form keys off `id_value_expr` (a slug may
    // reroute it); the live-validation form always uses `*id`.
    let edit_title_key = format!("{snake_name}.edit.title");
    let edit_title_ftl = format!("Edit {pascal_name} #{{ $id }}");
    let edit_id_arg = format!("&({id_value_expr}).to_string()");
    let edit_title = labels.expr_ref(
        &edit_title_key,
        &edit_title_ftl,
        &format!("&format!(\"Edit {pascal_name} #{{}}\", {id_value_expr})"),
        &[("id", &edit_id_arg)],
    );
    let edit_heading = labels.markup_expr(
        &edit_title_key,
        &edit_title_ftl,
        &format!("\"Edit {pascal_name} #\" ({id_value_expr})"),
        &[("id", &edit_id_arg)],
    );
    let edit_title_live = labels.expr_ref(
        &edit_title_key,
        &edit_title_ftl,
        &format!("&format!(\"Edit {pascal_name} #{{}}\", *id)"),
        &[("id", "&(*id).to_string()")],
    );
    let edit_heading_live = labels.markup_expr(
        &edit_title_key,
        &edit_title_ftl,
        &format!("\"Edit {pascal_name} #\" (*id)"),
        &[("id", "&(*id).to_string()")],
    );
    // `show_view` takes the locale by value: `t!` expands to `Locale::t(&locale, …)`, and a
    // `&Locale` binding would make that a `&&Locale`. Cloning is cheap (a tag and an `Arc`).
    let (show_view_locale_param, show_view_locale_arg, show_view_locale_arg_multiline) =
        if labels.enabled() {
            (
                "locale: Locale,\n    ",
                "locale.clone(), ",
                "locale.clone(), ",
            )
        } else {
            ("", "", "")
        };
    // The `update` success redirect reads the persisted `new.{f}`: an edited or re-derived
    // slug makes the path's old value 404 (issue #1260). `id` never changes.
    let update_redirect_expr: String =
        route_key_field.map_or_else(|| "*id".to_owned(), |f| format!("&new.{f}"));
    // Issue #1319: the live list is a `<ul>` with an SSE out-of-band swap contract that a
    // `data_table` search fragment would break. The model and repository still get
    // `searchable`.
    let search_enabled = !searchable.is_empty() && !live && !live_validation;
    // Issue #1312: bulk delete. A wrapping `<form>` would break the live list's swap
    // contract, and the sharded repository has no cross-shard `delete_many`.
    let bulk_delete_enabled = !live && !live_validation && !sharded;
    let validated_fields: Vec<&str> = validations.keys().map(String::as_str).collect();
    let unique_fields: Vec<&Field> = fields.iter().filter(|f| f.unique).collect();
    // Issue #1326: these get a `show_view` helper, `transition_controls` and a
    // `POST /{plural}/{{id}}/transitions/{field}` handler.
    let sm_fields: Vec<&Field> = fields
        .iter()
        .filter(|f| f.state_machine.is_some())
        .collect();
    let has_state_machine = !sm_fields.is_empty();
    // Issue #1318: read from `all_fields`, since `fields` (the form fields) omits
    // `lock_version`; it travels in a hidden input.
    let lock_version: Option<&Field> = crate::generate::model::lock_version_field(all_fields);
    // The Rust type of the version counter (`i32`/`i64`), used for the hidden
    // field's parse target and the shared `form_for` helper's parameter.
    let lock_version_ty: String = lock_version.map(Field::rust_type).unwrap_or_default();
    let update_columns = render_update_columns(plural, fields);
    let nullable_field_match = render_nullable_field_match(fields);
    // With no nullable (or constrained required numeric) field, the generated match is a
    // bare `false`, so `_name` avoids an unused-variable warning.
    let nullable_form_field_param = if fields
        .iter()
        .any(|f| f.nullable || is_constrained_required_numeric(f))
    {
        "name"
    } else {
        "_name"
    };
    let has_attachments = has_attachment_fields(fields);
    // Issues #1125/#1830: record-level authorization on the mutating HTML handlers and an
    // owner-scoped index. `owner_col` is read only when `owner_scoped_index` is set, so
    // `owner` is `Some` there.
    let owner_col = owner.unwrap_or("user_id");
    // Issue #1830: without an owner column the handlers still authorize, but the index
    // cannot filter by owner.
    let owner_scoped_index = authorize && owner.is_some();
    // Issue #1841: only the standard owner path's repository carries `owner = <col>`, so
    // only it can call `list_scoped`/`search_page_scoped`. The sharded and live owner
    // indexes keep a hand-written owner-filtered query.
    let owner_scoped_standard = owner_scoped_index && !sharded && !live && !live_validation;
    // #1315: `GET /{plural}/export.csv`. Emitted only where the index lists through a
    // repository call (`list_scoped` or `list`): the export uses their count-free siblings
    // (#2185), so it can never return rows the index does not show.
    //
    // Off for `--live` (no `ListQuery`), `--sharded` (`from_shard` covers one shard only),
    // and the hand-filtered owner indexes, where a second copy of the owner filter could
    // drift and leak rows. Must match the gate in `plan_scaffold_with_options_impl`, or
    // `main.rs` would mount a route this module never emitted.
    let export_enabled = owner_scoped_standard || (!owner_scoped_index && !live && !sharded);
    // #1393: the import decodes rows against the export's `CsvSchema`, so it needs the export.
    // An `#[encrypted]` form column is left out of the export (#1340) yet required by the
    // form, so no exported file could import. A model with no settable column would import
    // only defaults. `fields` is the form fields, so a `--default`ed encrypted column does
    // not count.
    //
    // Must match the `import_enabled` gate in `plan_scaffold_with_options_impl`.
    let import_enabled = import
        && export_enabled
        && !fields.iter().any(Field::is_encrypted)
        && fields.iter().any(|f| !f.kind.is_attachment());
    // #1349: the shared widgets' default English labels, translated through their setters.
    // The pager's are inline: `PagerOptions` lives within one statement, so a `&t!(…)`
    // temporary lasts long enough. `BulkActionsConfig` outlives its statement, so its
    // labels need bindings.
    let pager_labels = if labels.enabled() {
        format!(
            ".aria_label(&{}).prev_label(&{}).next_label(&{})",
            labels.lit("common.pagination", "Pagination"),
            labels.lit("common.previous", "Previous"),
            labels.lit("common.next", "Next"),
        )
    } else {
        String::new()
    };
    let (bulk_label_binds, bulk_labels) = if labels.enabled() && bulk_delete_enabled {
        (
            format!(
                "let l_bulk_submit = {};\n    let l_bulk_select = {};\n    ",
                labels.lit("common.delete.selected", "Delete selected"),
                labels.lit("common.select.row", "Select row"),
            ),
            ".submit_label(&l_bulk_submit).select_label(&l_bulk_select)".to_owned(),
        )
    } else {
        (String::new(), String::new())
    };
    // #2227: with `--i18n`, the changeset resolves each validator error code through the
    // bundle so the inline error matches the translated label.
    let changeset_build = render_changeset_build(snake_name, fields, validations, labels);
    let export_csv_text = if export_enabled {
        labels.lit("common.export.csv", "Export CSV")
    } else {
        String::new()
    };
    // #1332: the trash page with per-row restore and purge, for `--soft-delete` only. Off for:
    //
    //   * `--live`/`--live-validation`: `restore` does not broadcast, so open lists would
    //     keep showing a restored row as gone;
    //   * `--sharded`: `page_only_deleted` cannot merge per-shard pages;
    //   * an owner-scoped index: `list_scoped` has no deleted-rows sibling, and a hand-written
    //     owner filter could leak another user's rows.
    //
    // Must match the gate in `plan_scaffold_with_options_impl`.
    let trash_enabled = soft_delete && !live && !live_validation && !sharded && !owner_scoped_index;
    // #1358: must match the gate in `plan_scaffold_with_options_impl`. Looked up in
    // `all_fields`: the DB-managed `position` field is not a form field.
    let position_field = all_fields.iter().find(|f| f.kind.is_position());
    let reorder_enabled =
        position_field.is_some() && !live && !live_validation && !sharded && !owner_scoped_index;
    // Issue #1358: the Move up/down buttons are shared chrome; the flash names the model,
    // so it gets a per-resource key. Registered only when rendered.
    let (move_up_button, move_down_button, flash_moved) = if reorder_enabled {
        (
            labels.lit("common.move_up", "Move up"),
            labels.lit("common.move_down", "Move down"),
            labels.lit(
                &format!("{snake_name}.flash.moved"),
                &format!("{pascal_name} moved"),
            ),
        )
    } else {
        (String::new(), String::new(), String::new())
    };
    // #1358: with no `?sort=`, the plain index and the CSV export sort by the position
    // column, so `move_*` has a visible effect and the export matches the screen.
    // `export_csv` parses its own `ListQuery`, so it needs this too.
    let default_sort_let = position_field.map_or_else(String::new, |pf| {
        format!(
            "    let list_query = if list_query.sort().is_none() {{\n        \
             let __autumn_filters: Vec<(&str, &str)> = list_query.filters().collect();\n        \
             ListQuery::new(Some(\"{}\"), list_query.direction(), &__autumn_filters)\n    \
             }} else {{\n        list_query\n    }};\n",
            pf.name
        )
    });
    // Issue #1332: with a trash page the row is recoverable, and the flash says so.
    let destroy_flash = if trash_enabled {
        format!("{pascal_name} moved to Trash")
    } else {
        format!("{pascal_name} deleted")
    };
    // #1349: flash messages. Per-resource keys, as for `{snake}.new`: the participle must
    // agree with the noun (French "créé"/"créée").
    let flash_created = labels.lit(
        &format!("{snake_name}.flash.created"),
        &format!("{pascal_name} created"),
    );
    let flash_updated = labels.lit(
        &format!("{snake_name}.flash.updated"),
        &format!("{pascal_name} updated"),
    );
    let flash_destroyed = labels.lit(&format!("{snake_name}.flash.deleted"), &destroy_flash);
    // A count is safe as a Fluent argument (it has no gender), and a translator can add
    // plural rules with a selector on `$count`.
    let flash_bulk_cap = if bulk_delete_enabled {
        labels.expr(
            &format!("{snake_name}.flash.bulk_cap"),
            &format!("Select at most {{ $max }} {plural} at once"),
            &format!("format!(\"Select at most {{MAX_BULK_IDS}} {plural} at once\")"),
            &[("max", "&MAX_BULK_IDS.to_string()")],
        )
    } else {
        String::new()
    };
    let (flash_none_selected, flash_bad_selection, flash_bulk_deleted) = if bulk_delete_enabled {
        (
            labels.lit(
                &format!("{snake_name}.flash.none_selected"),
                &format!("No {plural} selected"),
            ),
            labels.lit(
                &format!("{snake_name}.flash.bad_selection"),
                &format!("That is not a valid selection of {plural}"),
            ),
            labels.expr(
                &format!("{snake_name}.flash.bulk_deleted"),
                &format!("Deleted {{ $count }} {plural}"),
                &format!("format!(\"Deleted {{}} {plural}\", allowed.len())"),
                &[("count", "&allowed.len().to_string()")],
            ),
        )
    } else {
        (String::new(), String::new(), String::new())
    };
    let (flash_restored, flash_purged) = if trash_enabled {
        (
            labels.lit(
                &format!("{snake_name}.flash.restored"),
                &format!("{pascal_name} restored — it is back in the list"),
            ),
            labels.lit(
                &format!("{snake_name}.flash.purged"),
                &format!("{pascal_name} permanently deleted"),
            ),
        )
    } else {
        (String::new(), String::new())
    };
    // Only the state-machine transition handler's 409 branch flashes this; a plain
    // `lock_version` edit form shows an inline banner. An unreferenced key fails
    // `autumn i18n check --strict`.
    let flash_stale =
        if lock_version.is_some() && all_fields.iter().any(|f| f.state_machine.is_some()) {
            labels.lit(
                &format!("{snake_name}.flash.stale"),
                &format!(
                    "This {snake_name} was changed by someone else since this page was loaded. \
                 Reload and try again."
                ),
            )
        } else {
            String::new()
        };
    // For handlers without a `state:` parameter. No trailing comma: each insertion site
    // supplies its own delimiter.
    let authz_params_full = if authorize {
        "\n    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,\
         \n    session: autumn_web::session::Session"
    } else {
        ""
    };
    // Attachment `create`/`update` already take `state: State<AppState>`; a second
    // `State(state)` would be a duplicate binding, so they gain only `session`.
    let authz_params_session_only = if authorize {
        "\n    session: autumn_web::session::Session"
    } else {
        ""
    };
    let create_update_authz_params = if has_attachments {
        authz_params_session_only
    } else {
        authz_params_full
    };
    let edit_destroy_authz_params = authz_params_full;
    // Attachment create/update deref their `State<AppState>` wrapper.
    let create_update_state_expr = if has_attachments { "&*state" } else { "&state" };
    let edit_destroy_state_expr = "&state";
    // `references` fields whose target model exists; the rest fall back to a numeric id.
    // These show the parent's display column on index and show (issue #1146).
    let display_reference_fields: Vec<&Field> = fields
        .iter()
        .filter(|f| f.kind.is_reference() && !missing_reference_targets.contains(&f.name))
        .collect();
    // The same fields render a form `<select>` of the parent's ids (issue #1135), in every
    // mode: `--live-validation` uses `render_live_reference_select` (issue #1750).
    let reference_fields: Vec<&Field> = display_reference_fields.clone();
    let has_reference_selects = !reference_fields.is_empty();

    // Issue #1130: views render through the app's shared `crate::layout`. Live views keep a
    // local `layout`: they need SSE/idiomorph `<head>` scripts and a morph-enabled `<body>`.
    let shared_layout = !live && !live_validation;
    let layout_fn = if shared_layout {
        "crate::layout"
    } else {
        "layout"
    };
    // The shared layout's `current_path` argument marks the active nav link; the live
    // layout has none.
    let cp = |path: &str| -> String {
        if shared_layout {
            format!("\"{path}\", ")
        } else {
            String::new()
        }
    };
    let cp_index = cp(&format!("/{plural}"));
    let cp_show = cp(&format!("/{plural}"));
    let cp_new = cp(&format!("/{plural}/new"));
    let cp_edit = cp(&format!("/{plural}"));
    // Issue #1240: `flash_messages()` sets a per-severity `role`/`aria-live`.
    let flash_arg = "flash_messages(&flash.consume().await)";

    // Issue #1146: render the parent's display column (`name`, `title`, the first string
    // column, or an explicit `{label:col}`) instead of the foreign-key id. A target with no
    // string column has no entry and keeps the id.
    let reference_displays: BTreeMap<String, ReferenceDisplay> = display_reference_fields
        .iter()
        .filter_map(|f| {
            resolve_reference_display(project_root, f, plural, all_fields)
                .map(|d| (f.name.clone(), d))
        })
        .collect();
    let model_form = render_model_form(
        pascal_name,
        fields,
        validations,
        nesting.map(|n| n.fk.as_str()),
        import_enabled,
        backend,
    );
    // `into_new` and the `From<&Row>` seed name each enum type.
    let enum_import_suffix: String =
        fields
            .iter()
            .filter_map(Field::enum_type_name)
            .fold(String::new(), |mut out, ty| {
                let _ = write!(out, ", {ty}");
                out
            });
    // Only the `--live` `update_stmt` names `Update{pascal_name}`; elsewhere the import would
    // be unused.
    let update_model_import: String = if live {
        format!(", Update{pascal_name}")
    } else {
        String::new()
    };
    let destroy_stmt = if live {
        if sharded {
            format!(
                "let repo = Pg{pascal_name}Repository::from_shard(&db);\n    \
                 repo.delete_by_id(*id).await?;\n    \
                 let deleted = 1;"
            )
        } else {
            "repo.delete_by_id(*id).await?;\n    let deleted = 1;".to_owned()
        }
    } else if soft_delete {
        // Filtering on `deleted_at IS NULL` makes a second delete a 404, like a hard delete.
        format!(
            "let deleted = diesel::update(\n        {plural}::table.{find_expr}.filter({plural}::deleted_at.is_null()),\n    )\n        \
                 .set({plural}::deleted_at.eq(Some(autumn_web::db::SqlDateTime::from(autumn_web::time::ambient_civil_utc()))))\n        \
                 .execute(&mut *db)\n        .await?;"
        )
    } else {
        format!(
            "let deleted = diesel::delete({plural}::table.{find_expr})\n        \
                 .execute(&mut *db)\n        .await?;"
        )
    };

    let create_stmt = if live {
        if sharded {
            format!(
                "let repo = Pg{pascal_name}Repository::from_shard(&db);\n    \
                 repo.save(&new).await?;"
            )
        } else {
            "repo.save(&new).await?;".to_owned()
        }
    } else {
        format!(
            "diesel::insert_into({plural}::table)\n        \
             .values({insert_record})\n        \
             .execute(&mut *db)\n        .await?;",
            insert_record = insert_record_expr(fields),
        )
    };

    let update_changeset_expr = render_update_changeset_expr(pascal_name, fields);
    let update_stmt = if live {
        if sharded {
            format!(
                "let repo = Pg{pascal_name}Repository::from_shard(&db);\n    \
                 let update_changes = {update_changeset_expr};\n    \
                 repo.update(*id, &update_changes).await?;\n    \
                 let updated = 1;"
            )
        } else {
            format!(
                "let update_changes = {update_changeset_expr};\n    \
                 repo.update(*id, &update_changes).await?;\n    \
                 let updated = 1;"
            )
        }
    } else {
        // Issue #1318: with `lock_version` the write is a compare-and-swap in one statement:
        // the expected version is in the `WHERE` and the bump in the `SET`. A concurrent
        // writer leaves this matching zero rows, which `updated == 0` turns into a 409.
        let lock_filter = lock_version.map_or_else(String::new, |_| {
            format!(".filter({plural}::lock_version.eq(expected_lock_version))")
        });
        // `update_columns` is empty when every other column is transition-only (#1326), so
        // the separator is conditional.
        //
        // The SQL `+ 1` raises `integer out of range` at the ceiling, where the repository's
        // `wrapping_add(1)` wraps. That is deliberate: a wrapped version can match a stale
        // client's. Use `lock_version:i64` for rows that churn past 2^31 saves;
        // `validate_lock_version_field` refuses a `--default` at the maximum.
        let lock_bump = lock_version.map_or_else(String::new, |_| {
            let sep = if update_columns.is_empty() { "" } else { ", " };
            format!("{sep}{plural}::lock_version.eq({plural}::lock_version + 1)")
        });
        format!(
            "let updated = diesel::update({plural}::table.{find_expr}{lock_filter})\n        \
             .set(({update_columns}{lock_bump}))\n        \
             .execute(&mut *db)\n        .await?;"
        )
    };

    // Issue #1236: only the `--live-validation` raw `<form>` tags use this; `form_for` sets
    // the enctype itself via `FieldControl::File`.
    let form_enctype = if has_attachments {
        " enctype=\"multipart/form-data\""
    } else {
        ""
    };

    let db_ty = if sharded { "ShardedDb" } else { "Db" };
    let create_signature = if live && !sharded {
        if has_attachments {
            format!(
                "flash: Flash, state: autumn_web::extract::State<autumn_web::AppState>, repo: Pg{pascal_name}Repository, body: Bytes"
            )
        } else {
            format!("flash: Flash, repo: Pg{pascal_name}Repository, body: Bytes")
        }
    } else {
        if has_attachments {
            format!(
                "flash: Flash, state: autumn_web::extract::State<autumn_web::AppState>, mut db: {db_ty}, body: Bytes"
            )
        } else {
            format!("flash: Flash, mut db: {db_ty}, body: Bytes")
        }
    };

    let update_signature = if live && !sharded {
        if has_attachments {
            format!(
                "flash: Flash,\n    state: autumn_web::extract::State<autumn_web::AppState>,\n    id: Path<{id_rust}>,\n    repo: Pg{pascal_name}Repository,\n    body: Bytes,"
            )
        } else {
            format!(
                "flash: Flash,\n    id: Path<{id_rust}>,\n    repo: Pg{pascal_name}Repository,\n    body: Bytes,"
            )
        }
    } else {
        if has_attachments {
            format!(
                "flash: Flash,\n    state: autumn_web::extract::State<autumn_web::AppState>,\n    id: Path<{id_rust}>,\n    mut db: {db_ty},\n    body: Bytes,"
            )
        } else {
            format!("flash: Flash,\n    {id_param_decl},\n    mut db: {db_ty},\n    body: Bytes,")
        }
    };

    let destroy_signature_arg = if live && !sharded {
        format!("repo: Pg{pascal_name}Repository")
    } else {
        format!("mut db: {db_ty}")
    };

    // Issue #1124: create/update re-render the form on a rejected submission, so they need
    // the CSRF and submit tokens. Inserted, not appended: axum requires the body-consuming
    // `Bytes` extractor to be last.
    let create_signature = create_signature.replacen(
        "flash: Flash",
        "flash: Flash, csrf: Option<CsrfToken>, csrf_field: Option<CsrfFormField>, \
         submit_token: Option<SubmitToken>, submit_field: Option<SubmitFormField>",
        1,
    );
    let update_signature = update_signature.replacen(
        "flash: Flash,",
        "flash: Flash,\n    csrf: Option<CsrfToken>,\n    csrf_field: Option<CsrfFormField>,\n    \
         submit_token: Option<SubmitToken>,\n    submit_field: Option<SubmitFormField>,",
        1,
    );

    // Issue #1349: the re-rendered form needs the locale too.
    let (create_signature, update_signature) = if labels.enabled() {
        (
            format!("locale: Locale, {create_signature}"),
            format!("locale: Locale,\n    {update_signature}"),
        )
    } else {
        (create_signature, update_signature)
    };

    // Issue #1135: reference selects load their options from the DB. Only the live
    // non-sharded `create`/`update` and `new_form` lack a `db` handle.
    let (create_signature, update_signature) = if has_reference_selects && live && !sharded {
        (
            create_signature.replacen("body: Bytes", &format!("mut db: {db_ty}, body: Bytes"), 1),
            update_signature.replacen(
                "body: Bytes",
                &format!("mut db: {db_ty},\n    body: Bytes"),
                1,
            ),
        )
    } else {
        (create_signature, update_signature)
    };
    let new_form_db_param = if has_reference_selects {
        format!("mut db: {db_ty},\n    ")
    } else {
        String::new()
    };

    // Issues #1125/#1830: the authorize extractors. `destroy` has no body extractor, so they
    // are appended there.
    let (create_signature, update_signature, destroy_signature_arg) = if authorize {
        (
            create_signature.replacen(
                "body: Bytes",
                &format!("{create_update_authz_params},\n    body: Bytes"),
                1,
            ),
            update_signature.replacen(
                "\n    body: Bytes",
                &format!("{create_update_authz_params},\n    body: Bytes"),
                1,
            ),
            format!("{destroy_signature_arg},{edit_destroy_authz_params}"),
        )
    } else {
        (create_signature, update_signature, destroy_signature_arg)
    };

    // Issue #1236: attachment scaffolds stream a `Multipart` body instead of `Bytes`. The
    // transforms above all insert before `body: Bytes`, so it stays last.
    let (create_signature, update_signature) = if has_attachments {
        (
            create_signature.replace(
                "body: Bytes",
                "mut multipart: autumn_web::extract::Multipart",
            ),
            update_signature.replace(
                "body: Bytes",
                "mut multipart: autumn_web::extract::Multipart",
            ),
        )
    } else {
        (create_signature, update_signature)
    };

    // The attachment path rebuilds a urlencoded body from the multipart text parts and
    // reuses `decode_form`, so the empty-nullable-field filtering lives in one place.
    let decode_call = "decode_form(body)?".to_owned();
    let decode_form_sig = format!("fn decode_form(body: Bytes) -> AutumnResult<{pascal_name}Form>");
    let into_new_call = "into_new(changeset.data())?".to_owned();

    let attachment_fields: Vec<&Field> = fields.iter().filter(|f| f.kind.is_attachment()).collect();

    // #1236: a `Blob` stores a key, not a URL, so the show and edit views ask the `BlobStore`
    // for a signed, time-bounded link. Without a backend that signs, they show the file
    // name without a link instead of failing the page.
    //
    // #1349: the whole `(image/png, 17 bytes)` pattern comes from the bundle so a translator
    // can reorder it and make the unit agree with the number. The argument is `media`, not
    // `type`: it becomes a Rust identifier in the `t!` expansion, and `type` is a keyword.
    let attachment_locale_param = if labels.enabled() {
        "locale: &autumn_web::i18n::Locale,\n    "
    } else {
        ""
    };
    let attachment_locale_arg = if labels.enabled() { "&locale, " } else { "" };
    // `markup_expr` records the key as used, so call it only when the helper is emitted: an
    // unreferenced key fails `autumn i18n check --strict`.
    let attachment_meta_markup = if has_attachments {
        labels.markup_expr(
            "common.attachment.meta",
            "({ $media }, { $size } bytes)",
            "\"(\" (blob.content_type) \", \" (blob.byte_size) \" bytes)\"",
            &[
                ("media", "&blob.content_type"),
                ("size", "&blob.byte_size.to_string()"),
            ],
        )
    } else {
        String::new()
    };
    let attachment_read_back_helpers = if has_attachments {
        format!(
            "\n/// The dot-extension to give a stored blob, derived from the browser-supplied\n\
             /// filename so a downloaded file still opens in the right application.\n\
             ///\n\
             /// Deliberately paranoid: the submitted name is attacker-controlled and this\n\
             /// becomes part of a `BlobStore` key, so only a short run of ASCII\n\
             /// alphanumerics survives — lowercased, because keys must be lowercase and\n\
             /// portable across the local and S3 backends — and `.meta` (reserved by the\n\
             /// local backend for its sidecar files) is dropped. Returns `\"\"` when there\n\
             /// is nothing safe to use; the unique part of the key is the timestamp +\n\
             /// UUID in front of it either way.\n\
             fn upload_extension(file_name: Option<&str>) -> String {{\n    \
             let ext = file_name\n        \
             .and_then(|name| name.rsplit(['/', '\\\\']).next())\n        \
             .and_then(|name| name.rsplit_once('.'))\n        \
             .map(|(_, ext)| ext.to_ascii_lowercase())\n        \
             .unwrap_or_default();\n    \
             if ext.is_empty()\n        \
             || ext.len() > 8\n        \
             || ext == \"meta\"\n        \
             || !ext.chars().all(|c| c.is_ascii_alphanumeric())\n    \
             {{\n        \
             return String::new();\n    \
             }}\n    \
             format!(\".{{ext}}\")\n\
             }}\n\n\
             /// Media types this scaffold is willing to hand out a URL for.\n\
             ///\n\
             /// SECURITY: the local backend serves blobs from THIS app's origin and\n\
             /// replays the content type they were uploaded under, setting no\n\
             /// `Content-Disposition`; the default CSP allows `script-src 'self'`. So a\n\
             /// stored `text/html` or `image/svg+xml` reached by direct NAVIGATION would\n\
             /// run as same-origin script with the visitor's cookies — and an anchor's\n\
             /// `download` attribute governs clicks on that anchor, not navigation to\n\
             /// the URL. A URL is therefore only ever issued for types a browser either\n\
             /// renders inertly (images, PDF, plain text, media) or simply downloads\n\
             /// (archives, office documents); an unlisted type still shows on the page,\n\
             /// just without a link.\n\
             ///\n\
             /// Fail-CLOSED by design. Widen it freely for inert types you accept, but\n\
             /// do NOT add `text/html`, `application/xhtml+xml`, `image/svg+xml`, any\n\
             /// `*/xml`, or any script type unless you are serving uploads from a\n\
             /// SEPARATE origin. Constraining `security.upload.allowed_mime_types` in\n\
             /// `autumn.toml` is the complementary control on the write side.\n\
             const LINKABLE_CONTENT_TYPES: &[&str] = &[\n    \
             // Rendered inertly by the browser.\n    \
             \"image/png\",\n    \
             \"image/jpeg\",\n    \
             \"image/gif\",\n    \
             \"image/webp\",\n    \
             \"image/avif\",\n    \
             \"image/bmp\",\n    \
             \"application/pdf\",\n    \
             \"text/plain\",\n    \
             \"text/csv\",\n    \
             \"audio/mpeg\",\n    \
             \"audio/ogg\",\n    \
             \"audio/wav\",\n    \
             \"video/mp4\",\n    \
             \"video/webm\",\n    \
             // No inline renderer, so the browser downloads rather than executes.\n    \
             \"application/zip\",\n    \
             \"application/gzip\",\n    \
             \"application/octet-stream\",\n    \
             \"application/msword\",\n    \
             \"application/vnd.ms-excel\",\n    \
             \"application/vnd.openxmlformats-officedocument.wordprocessingml.document\",\n    \
             \"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet\",\n    \
             \"application/vnd.openxmlformats-officedocument.presentationml.presentation\",\n\
             ];\n\n\
             /// Signed, time-bounded URL for a stored attachment (issue #1236).\n\
             ///\n\
             /// `None` — so `attachment_link` renders the file name without a link\n\
             /// rather than failing the page — when the column is NULL, the app has no\n\
             /// `[storage]` backend configured, the media type is not in\n\
             /// `LINKABLE_CONTENT_TYPES`, the blob belongs to a different storage\n\
             /// provider, or the backend declined to sign.\n\
             ///\n\
             /// The {ATTACHMENT_URL_TTL_SECS}-second window is set here, not read from\n\
             /// config: `storage.local.default_url_expiry_secs` applies only when the\n\
             /// caller passes `Duration::ZERO`, and the S3 backend has no such fallback.\n\
             /// Change the literal below to widen or narrow it.\n\
             async fn attachment_url(\n    \
             state: &autumn_web::AppState,\n    \
             blob: Option<&autumn_web::storage::Blob>,\n\
             ) -> Option<String> {{\n    \
             let blob = blob?;\n    \
             // Compare on the media-type ESSENCE: a stored type may carry parameters\n    \
             // (`text/plain; charset=utf-8`).\n    \
             let essence = blob\n        \
             .content_type\n        \
             .split(';')\n        \
             .next()\n        \
             .unwrap_or_default()\n        \
             .trim()\n        \
             .to_ascii_lowercase();\n    \
             if !LINKABLE_CONTENT_TYPES.contains(&essence.as_str()) {{\n        \
             return None;\n    \
             }}\n    \
             let store = state\n        \
             .extension::<autumn_web::storage::BlobStoreState>()?\n        \
             .store()\n        \
             .clone();\n    \
             // A blob recorded against a different provider is not this store's object.\n    \
             // Signing its key would produce a link to nothing — or, if that key happens\n    \
             // to exist here, to unrelated bytes. `Blob::provider_id` exists to catch\n    \
             // exactly this after a backend swap.\n    \
             if blob.provider_id != store.provider_id() {{\n        \
             autumn_web::reexports::tracing::warn!(\n            \
             blob_provider = %blob.provider_id,\n            \
             store_provider = %store.provider_id(),\n            \
             key = %blob.key,\n            \
             \"attachment belongs to a different storage provider; rendering it without a link\"\n        \
             );\n        \
             return None;\n    \
             }}\n    \
             match store\n        \
             .presigned_url(&blob.key, std::time::Duration::from_secs({ATTACHMENT_URL_TTL_SECS}))\n        \
             .await\n    \
             {{\n        \
             Ok(url) => Some(url),\n        \
             Err(err) => {{\n            \
             autumn_web::reexports::tracing::warn!(\n                \
             error = %err,\n                \
             key = %blob.key,\n                \
             \"could not sign a URL for a stored attachment; rendering it without a link\"\n            \
             );\n            \
             None\n        \
             }}\n    \
             }}\n\
             }}\n\n\
             /// Render a stored attachment: a download link when a signed URL is\n\
             /// available, the file name alone when it isn't, and an em dash when the\n\
             /// column is NULL. `label` is the column's name — `Blob` records the store\n\
             /// key, media type and size but not the original filename, so the link is\n\
             /// labelled `<label>.<ext>` rather than with the opaque key.\n\
             ///\n\
             /// The link carries `download` so a same-origin click SAVES the file rather\n\
             /// than rendering it in a tab. It is a convenience, NOT the security\n\
             /// boundary — it governs clicks on this anchor only, and browsers ignore it\n\
             /// entirely for the cross-origin URL an S3 backend returns (so an S3-hosted\n\
             /// image opens inline instead of saving; encode a response\n\
             /// `Content-Disposition` into the presign if that matters to you). What\n\
             /// actually keeps a stored `.html`/`.svg` from running as same-origin script\n\
             /// is `attachment_url` refusing to issue a URL for it at all — see\n\
             /// `LINKABLE_CONTENT_TYPES`.\n\
             ///\n\
             /// Emitted as a raw `<a>` rather than `autumn_web::a11y::Link` because that\n\
             /// primitive has no `download` builder.\n\
             fn attachment_link(\n    \
             {attachment_locale_param}blob: Option<&autumn_web::storage::Blob>,\n    \
             url: Option<&str>,\n    \
             label: &str,\n\
             ) -> Markup {{\n    \
             let Some(blob) = blob else {{\n        \
             return html! {{ \"—\" }};\n    \
             }};\n    \
             let file_name = match blob.key.rsplit('/').next().and_then(|s| s.rsplit_once('.')) {{\n        \
             Some((_, ext)) => format!(\"{{label}}.{{ext}}\"),\n        \
             None => label.to_owned(),\n    \
             }};\n    \
             html! {{\n        \
             @if let Some(url) = url {{\n            \
             a href=(url) download=(file_name) {{ (file_name) }}\n        \
             }} @else {{\n            \
             span {{ (file_name) }}\n        \
             }}\n        \
             \" \"\n        \
             span class=\"autumn-attachment__meta\" {{ {attachment_meta_markup} }}\n    \
             }}\n\
             }}\n"
        )
    } else {
        String::new()
    };

    // The index does not sign URLs: `widgets::Column`'s cell closure is synchronous and
    // `presigned_url` is async. Only `show` resolves one per attachment column.
    //
    // Generated code is linted by the app, so emitting `&state` where `state` is already a
    // `&AppState` would trip `clippy::needless_borrow`. `authorize` destructures `State(state)` to
    // a bare `AppState` and borrows it; the unauthorized form derefs the `State<_>` wrapper. The
    // `show_view` helper is handed a `&AppState` and passes it as is.
    let show_state_recv = if authorize { "&state" } else { "&*state" };
    let mut show_attachment_url_binds = String::new();
    let mut show_view_attachment_url_binds = String::new();
    for f in &attachment_fields {
        let name = &f.name;
        let _ = writeln!(
            show_attachment_url_binds,
            "    let {name}_url = attachment_url({show_state_recv}, row.{name}.as_ref()).await;"
        );
        let _ = writeln!(
            show_view_attachment_url_binds,
            "    let {name}_url = attachment_url(state, row.{name}.as_ref()).await;"
        );
    }
    // An attachment scaffold gives `show` a `State` extractor (rendering needs the blob store) and,
    // unless `--no-policy`, a `can_show` policy check. The signed URL it renders is a bearer
    // capability: the serving route checks only the signature, not the session or policy. The
    // default policy's `can_show` returns true, so the check changes nothing until an author
    // narrows it. Scaffolds without attachments keep the unauthorized `show`.
    let (show_state_param, show_state_param_line, show_authz_call) = if has_attachments && authorize
    {
        (
            ", autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>, session: autumn_web::session::Session",
            "\n    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,\n    session: autumn_web::session::Session,",
            format!(
                "    autumn_web::authorization::authorize::<{pascal_name}>(&state, &session, \"show\", &row).await?;\n"
            ),
        )
    } else if has_attachments {
        (
            ", state: autumn_web::extract::State<autumn_web::AppState>",
            "\n    state: autumn_web::extract::State<autumn_web::AppState>,",
            String::new(),
        )
    } else {
        ("", "", String::new())
    };
    // The state-machine variant renders through a shared `show_view` helper, called by `show` and
    // by each transition's 422 re-render, so the state is passed as a plain `&AppState`. `&state`
    // coerces to it from both binding shapes.
    let (show_view_state_param, show_view_state_arg_call) = if has_attachments {
        ("\n    state: &autumn_web::AppState,", ", &state")
    } else {
        ("", "")
    };

    // A file `<input>` cannot be repopulated, so the edit form shows which file is already stored.
    // This lives in the shared edit body, which `update` also re-renders at 422; that is why
    // `update` loads `current` before validating. The body reads the row as `current`, so
    // `edit_form` renames its own row to match.
    let edit_current_bind = if has_attachments {
        "// `current` is the name the shared edit body — and `update`, which\n             // re-renders that same body at 422 — reads the row through, so the\n             // stored-attachment block below can't drift between the two.\n             let current = row;\n    "
    } else {
        ""
    };
    // #1318: the two bindings the shared edit body reads for optimistic locking. `edit_form` is
    // the first look at the record, so it never shows the conflict banner. `update`'s re-render
    // branches bind the same names (see `update_lock_version_preamble` and
    // `update_zero_rows_block`).
    let edit_lock_binds = if lock_version.is_some() {
        "let lock_version_value = row.lock_version;\n    let lock_conflict = false;\n    "
    } else {
        ""
    };
    // `edit_form` authorizes by default and so already owns a destructured
    // `state`; `--no-policy` scaffolds add their own wrapper.
    let edit_form_state_param = if has_attachments && !authorize {
        "\n    state: autumn_web::extract::State<autumn_web::AppState>,"
    } else {
        ""
    };
    let mut edit_attachment_url_binds = String::new();
    let mut edit_current_attachment_markup = String::new();
    for f in &attachment_fields {
        let name = &f.name;
        let label = humanize_label(name);
        // #1349: one key per field rather than a shared pattern, for grammatical agreement. The
        // `attachment_link` argument stays the raw column name: it is the download filename stem,
        // not a label.
        let current_label = labels.markup(
            &format!("{snake_name}.attachment.{name}.current"),
            &format!("Current {label}: "),
        );
        let _ = writeln!(
            edit_attachment_url_binds,
            "        let {name}_url = attachment_url(&state, current.{name}.as_ref()).await;"
        );
        let _ = write!(
            edit_current_attachment_markup,
            "@if let Some(blob) = current.{name}.as_ref() {{\n            \
             p class=\"autumn-field__current\" {{ {current_label} (attachment_link({attachment_locale_arg}Some(blob), {name}_url.as_deref(), \"{name}\")) }}\n        \
             }}\n        "
        );
    }

    // Unit tests for the read-back helpers ship inside the routes module: a `tests/` integration
    // binary cannot import a project's bin crate. Under `--i18n` the tests give the `Locale` a real
    // one-key bundle, because the bare `Locale::new` falls back to the key and the assertions would
    // no longer prove the media type and byte count are rendered.
    let (attachment_test_locale_helper, attachment_test_locale_arg) = if labels.enabled() {
        (
            r#"
    fn locale() -> autumn_web::i18n::Locale {
        let mut en = std::collections::HashMap::new();
        en.insert(
            "common.attachment.meta".to_owned(),
            "({ $media }, { $size } bytes)".to_owned(),
        );
        let mut messages = std::collections::HashMap::new();
        messages.insert("en".to_owned(), en);
        let config = autumn_web::i18n::I18nConfig::default();
        let bundle = autumn_web::i18n::Bundle::from_messages(messages, &config);
        autumn_web::i18n::Locale::new("en").with_bundle(std::sync::Arc::new(bundle))
    }
"#,
            "&locale(), ",
        )
    } else {
        ("", "")
    };
    let attachment_read_back_unit_tests = if has_attachments {
        format!(
            r#"

#[cfg(test)]
mod attachment_read_back_tests {{
    use super::{{LINKABLE_CONTENT_TYPES, attachment_link, upload_extension}};
    use autumn_web::storage::Blob;

    fn blob(key: &str) -> Blob {{
        Blob::new("test", key, "image/png", 17)
    }}
{attachment_test_locale_helper}
    #[test]
    fn renders_an_em_dash_when_the_column_is_null() {{
        assert_eq!(attachment_link({attachment_test_locale_arg}None, None, "cover").into_string(), "\u{{2014}}");
    }}

    #[test]
    fn labels_the_link_from_the_column_and_the_stored_extension() {{
        let stored = blob("posts/cover/1700000000_abc.png");
        let html = attachment_link({attachment_test_locale_arg}Some(&stored), Some("/_blobs/x?sig=1"), "cover").into_string();
        assert!(html.contains("href=\"/_blobs/x?sig=1\""), "{{html}}");
        // Not the opaque key: a download has to land with a usable name.
        assert!(html.contains("download=\"cover.png\""), "{{html}}");
        assert!(html.contains(">cover.png<"), "{{html}}");
        assert!(html.contains("image/png"), "{{html}}");
        assert!(html.contains("17 bytes"), "{{html}}");
    }}

    #[test]
    fn drops_the_anchor_when_no_url_could_be_signed() {{
        let stored = blob("posts/cover/1700000000_abc.png");
        let html = attachment_link({attachment_test_locale_arg}Some(&stored), None, "cover").into_string();
        assert!(!html.contains("<a "), "{{html}}");
        assert!(html.contains("cover.png"), "{{html}}");
    }}

    #[test]
    fn refuses_to_link_content_types_that_execute_as_same_origin_script() {{
        // The local backend replays the stored content type from THIS origin with
        // no `Content-Disposition`, and the default CSP allows `script-src 'self'`,
        // so navigating to a stored `.html`/`.svg` would run it as same-origin
        // script. `attachment_url` must not hand out a URL for those at all.
        for dangerous in [
            "text/html",
            "image/svg+xml",
            "application/xhtml+xml",
            "text/xml",
            "application/xml",
            "text/javascript",
            "application/javascript",
        ] {{
            assert!(
                !LINKABLE_CONTENT_TYPES.contains(&dangerous),
                "{{dangerous}} must never be linkable"
            );
        }}
        // The ordinary upload types a scaffold is actually used for stay linkable.
        for safe in ["image/png", "image/jpeg", "application/pdf", "text/plain"] {{
            assert!(LINKABLE_CONTENT_TYPES.contains(&safe), "{{safe}} should link");
        }}
    }}

    #[test]
    fn keeps_only_a_short_safe_lowercase_extension() {{
        assert_eq!(upload_extension(Some("holiday.PNG")), ".png");
        assert_eq!(upload_extension(Some("archive.tar.gz")), ".gz");
        // No extension to take, or nothing safe to take.
        assert_eq!(upload_extension(None), "");
        assert_eq!(upload_extension(Some("noextension")), "");
        assert_eq!(upload_extension(Some("a.verylongextension")), "");
        assert_eq!(upload_extension(Some("evil.p g")), "");
        assert_eq!(upload_extension(Some("evil.p/g")), "");
        // `.meta` is the local backend's sidecar suffix and is reserved.
        assert_eq!(upload_extension(Some("sneaky.meta")), "");
        // A traversal attempt keeps nothing but the final extension.
        assert_eq!(upload_extension(Some("../../etc/passwd.png")), ".png");
    }}
}}
"#,
        )
    } else {
        String::new()
    };

    // #1872: create and update stream each upload to the blob store before validation and the DB
    // write, so every early return after a save must delete the saved blobs. Each save pushes its
    // key onto `saved_blob_keys`; a preserved existing blob is never enrolled.
    //
    // Every `?` in the multipart parse-and-decode span runs inside one `async { … }.await` block
    // whose `Err` goes through a single cleanup path (`form_decode_block`). The early returns after
    // that block (validation, `into_new`, the unique-violation 422, the DB error, the update's
    // current-row load) splice `{blob_cleanup}` before their `return`.
    let blob_cleanup = if has_attachments {
        "for key in &saved_blob_keys {\n        let _ = store.delete(key).await;\n    }\n    "
    } else {
        ""
    };
    // #1872: this check runs after the upload was saved, so a plain `?` would orphan the blob
    // when the policy denies the actor.
    let authz_attachment_update = if authorize && has_attachments {
        format!(
            "if let Err(err) = autumn_web::authorization::authorize::<{pascal_name}>({create_update_state_expr}, &session, \"update\", &current).await {{\n        \
             {blob_cleanup}return Err(err);\n    \
             }}\n    "
        )
    } else {
        String::new()
    };
    let form_decode_block = if has_attachments {
        let mut blob_decls = String::new();
        let mut match_arms = String::new();
        for f in &attachment_fields {
            let name = &f.name;
            let _ = writeln!(
                blob_decls,
                "    let mut {name}_blob: Option<autumn_web::storage::Blob> = None;"
            );
            // Push the key right after each save so later early returns can delete it. A failed
            // save is covered by the cleanup path around the parse block.
            let _ = write!(
                match_arms,
                "            Some(\"{name}\") => {{\n                \
                 if field.file_name().is_some_and(|file_name| !file_name.is_empty()) {{\n                    \
                 let key = format!(\n                        \
                 \"{plural}/{name}/{{}}_{{}}{{}}\",\n                        \
                 autumn_web::time::ambient_now().as_nanosecond(),\n                        \
                 uuid::Uuid::new_v4(),\n                        \
                 upload_extension(field.file_name())\n                    \
                 );\n                    \
                 let blob = field.save_to_blob_store(&*store, key).await?;\n                    \
                 saved_blob_keys.push(blob.key.clone());\n                    \
                 {name}_blob = Some(blob);\n                \
                 }}\n            \
                 }}\n"
            );
        }
        format!(
            "let store = state\n        \
             .extension::<autumn_web::storage::BlobStoreState>()\n        \
             .ok_or_else(|| AutumnError::internal_server_error_msg(\"storage not configured\"))?\n        \
             .store()\n        \
             .clone();\n    \
             let mut saved_blob_keys: Vec<String> = Vec::new();\n\
             {blob_decls}    \
             let __parse_result: AutumnResult<{pascal_name}Form> = async {{\n        \
             let mut form_pairs: Vec<(String, String)> = Vec::new();\n        \
             while let Some(field) = multipart.next_field().await? {{\n            \
             let field_name = field.name().map(str::to_owned);\n            \
             match field_name.as_deref() {{\n\
             {match_arms}            \
             Some(other) => {{\n                \
             let value = String::from_utf8(field.bytes_limited().await?)\n                    \
             .map_err(|_| AutumnError::bad_request_msg(\"form field was not valid UTF-8\"))?;\n                \
             form_pairs.push((other.to_owned(), value));\n            \
             }}\n            \
             None => {{}}\n        \
             }}\n        \
             }}\n        \
             let encoded = url::form_urlencoded::Serializer::new(String::new())\n            \
             .extend_pairs(form_pairs.iter().map(|(key, value)| (key.as_str(), value.as_str())))\n            \
             .finish();\n        \
             let form = decode_form(Bytes::from(encoded))?;\n        \
             Ok(form)\n    \
             }}\n    \
             .await;\n    \
             let form = match __parse_result {{\n        \
             Ok(form) => form,\n        \
             Err(err) => {{\n            \
             {blob_cleanup}return Err(err);\n        \
             }}\n    \
             }};"
        )
    } else {
        format!("let form = {decode_call};")
    };
    // #1872: with attachments `into_new` runs after the blob save, so its error path deletes the
    // saved blobs before returning.
    let into_new_bind = format!(
        "let mut new = match into_new(changeset.data()) {{\n        \
         Ok(new) => new,\n        \
         Err(err) => {{\n            \
         {blob_cleanup}return Err(err);\n        \
         }}\n    \
         }};"
    );
    // Create binds each streamed blob; a `None` blob leaves the column NULL.
    //
    // #1260: on create, a blank slug is derived from the `from` field with `autumn_web::slugify`,
    // then suffixed `-2`, `-3`, … until free, so two posts titled "Hello" get distinct URLs
    // instead of a 422. A submitted slug passes through; unique-violation handling still applies.
    //
    // A derived slug equal to a static sibling segment ("new", "search", "trash", "import") counts
    // as taken: the router prefers the static route over `GET /{plural}/{slug}`, so the record's
    // show page would be unreachable. Only derived slugs are checked against these.
    let reserved_segment_guard = {
        let mut guard = String::from("candidate != \"new\"");
        if search_enabled {
            guard.push_str(" && candidate != \"search\"");
        }
        if trash_enabled {
            guard.push_str(" && candidate != \"trash\"");
        }
        if import_enabled {
            guard.push_str(" && candidate != \"import\"");
        }
        guard
    };
    #[allow(clippy::option_if_let_else)] // nested map_or_else closures read worse here
    let slug_derive_block = if let Some(slug) = slug_field {
        let field = &slug.name;
        let from = slug
            .constraints
            .from
            .as_deref()
            .expect("parse_fields guarantees a slug field carries a `from` constraint");
        format!(
            "\n    if new.{field}.is_empty() {{\n        \
             let base = autumn_web::slugify(&new.{from});\n        \
             let mut candidate = base.clone();\n        \
             let mut suffix: i64 = 2;\n        \
             loop {{\n            \
             let count: i64 = {plural}::table\n                \
             .filter({plural}::{field}.eq(&candidate))\n                \
             .count()\n                \
             .get_result(&mut *db)\n                \
             .await?;\n            \
             if count == 0 && {reserved_segment_guard} {{\n                \
             break;\n            \
             }}\n            \
             candidate = format!(\"{{base}}-{{suffix}}\");\n            \
             suffix += 1;\n        \
             }}\n        \
             new.{field} = candidate;\n    \
             }}"
        )
    } else {
        String::new()
    };
    let create_new_block = if has_attachments {
        let mut binds = String::new();
        for f in &attachment_fields {
            let name = &f.name;
            let _ = write!(binds, "\n    new.{name} = {name}_blob;");
        }
        format!("{into_new_bind}{binds}")
    } else if slug_field.is_some() {
        format!("let mut new = {into_new_call};{slug_derive_block}")
    } else {
        format!("let new = {into_new_call};")
    };
    // Clearing the slug on edit re-derives it the same way, rather than saving an empty slug that
    // breaks the record's own `/{slug}` route. The collision probe excludes the record's own row
    // (`{id_value_expr}`), or an unchanged title would collide with itself and gain a `-2` suffix.
    #[allow(clippy::option_if_let_else)] // nested map_or_else closures read worse here
    let update_slug_derive_block = if let Some(slug) = slug_field {
        let field = &slug.name;
        let from = slug
            .constraints
            .from
            .as_deref()
            .expect("parse_fields guarantees a slug field carries a `from` constraint");
        format!(
            "\n    if new.{field}.is_empty() {{\n        \
             let base = autumn_web::slugify(&new.{from});\n        \
             let mut candidate = base.clone();\n        \
             let mut suffix: i64 = 2;\n        \
             loop {{\n            \
             let count: i64 = {plural}::table\n                \
             .filter({plural}::{field}.eq(&candidate))\n                \
             .filter({plural}::{field}.ne({id_value_expr}))\n                \
             .count()\n                \
             .get_result(&mut *db)\n                \
             .await?;\n            \
             if count == 0 && {reserved_segment_guard} {{\n                \
             break;\n            \
             }}\n            \
             candidate = format!(\"{{base}}-{{suffix}}\");\n            \
             suffix += 1;\n        \
             }}\n        \
             new.{field} = candidate;\n    \
             }}"
        )
    } else {
        String::new()
    };
    // Update keeps the stored blob when no new file was uploaded (`<field>_blob.or(current…)`).
    // The current row is loaded, through the same handle the update uses, before the validation
    // guard (#1236): every 422 re-render must show the stored file. Loading first also runs the
    // record policy before any re-render.
    let (update_load_and_authorize_block, update_new_block) = if has_attachments {
        // #1872: this load runs after the blob save, so its error paths clean up first.
        let load_current = if live && !sharded {
            format!(
                "let current = match repo.find_by_id(*id).await {{\n        \
                 Ok(Some(current)) => current,\n        \
                 Ok(None) => {{\n            \
                 {blob_cleanup}return Err(AutumnError::not_found_msg(format!(\"{pascal_name} with id {{}} not found\", *id)));\n        \
                 }}\n        \
                 Err(err) => {{\n            \
                 {blob_cleanup}return Err(err);\n        \
                 }}\n    \
                 }};\n    "
            )
        } else if sharded {
            format!(
                "let current = match Pg{pascal_name}Repository::from_shard(&db).find_by_id(*id).await {{\n        \
                 Ok(Some(current)) => current,\n        \
                 Ok(None) => {{\n            \
                 {blob_cleanup}return Err(AutumnError::not_found_msg(format!(\"{pascal_name} with id {{}} not found\", *id)));\n        \
                 }}\n        \
                 Err(err) => {{\n            \
                 {blob_cleanup}return Err(err);\n        \
                 }}\n    \
                 }};\n    "
            )
        } else {
            format!(
                "let current: {pascal_name} = match {plural}::table\n        \
                 .find(*id)\n        \
                 .select({pascal_name}::as_select())\n        \
                 .first(&mut *db)\n        \
                 .await\n    \
                 {{\n        \
                 Ok(current) => current,\n        \
                 Err(err) => {{\n            \
                 {blob_cleanup}return Err(AutumnError::not_found(err));\n        \
                 }}\n    \
                 }};\n    "
            )
        };
        let mut binds = String::new();
        for f in &attachment_fields {
            let name = &f.name;
            // Clone, not move: the unique-violation 422 still renders the stored attachment
            // from `current`.
            let _ = write!(
                binds,
                "\n    new.{name} = {name}_blob.or(current.{name}.clone());"
            );
        }
        (
            format!("{load_current}{authz_attachment_update}"),
            format!("{into_new_bind}{binds}"),
        )
    } else if slug_field.is_some() {
        (
            String::new(),
            format!("let mut new = {into_new_call};{update_slug_derive_block}"),
        )
    } else {
        (String::new(), format!("let new = {into_new_call};"))
    };

    // Shared re-render bodies: the GET handlers' `layout(...)` markup, reused by the 422 branches
    // so the form cannot drift. Both read a `Changeset<{Pascal}Form>` named `changeset` and the
    // CSRF params.
    //
    // #1135: the standard scaffold renders the form through one `{snake}_form_for` helper.
    // `--live-validation` emits each field itself: its htmx inputs (`text_input_htmx`) have no
    // `FieldControl` equivalent.
    //
    // #1318: the conflict banner above the edit form, gated on the `lock_conflict` binding every
    // splice site provides, so a stale submit returns the author to their own edits with an
    // explanation instead of a bare 409. Its key is recorded only when the scaffold has a lock
    // column: an `en.ftl` key no view references fails `autumn i18n check --strict`.
    let lock_conflict_banner = if lock_version.is_some() {
        format!(
            "@if lock_conflict {{\n            \
             p class=\"autumn-flash autumn-flash--error\" role=\"alert\" {{\n                \
             {}\n            \
             }}\n        \
             }}\n        ",
            labels.markup(
                "common.lock.conflict",
                "This record was changed by someone else since you opened it. \
                 Your changes are shown below — review them and save again to apply them.",
            )
        )
    } else {
        String::new()
    };
    // The `--live-validation` form is raw markup rather than a `form_for` call,
    // so its hidden version input is spliced straight into the `<form>` body.
    let lock_version_hidden_input = if lock_version.is_some() {
        "            input type=\"hidden\" name=\"lock_version\" value=(lock_version_value);\n"
    } else {
        ""
    };
    // `lock_version` is read off the raw body, not through `{Pascal}Form`: it is not an editable
    // column, and `serde_urlencoded` ignores the unknown pair. A missing or unparsable value is a
    // 400, not `0`, which could match a fresh row.
    //
    // It takes the first `lock_version` pair that parses: the CSRF and submit-token field names
    // are configurable, so an app may name one `lock_version`, and those hidden inputs come first
    // in the body.
    let lock_version_parser = lock_version.map_or_else(String::new, |_| {
        format!(
            "\n/// Read the hidden `lock_version` the edit form was rendered with\n\
             /// (issue #1318).\n\
             ///\n\
             /// This is the version the author was looking at, NOT the version to\n\
             /// write — the `UPDATE` uses it as a `WHERE` guard and increments the\n\
             /// column itself, so a row that moved on in the meantime matches zero\n\
             /// rows and the handler re-renders at 409.\n\
             fn parse_lock_version(body: &Bytes) -> AutumnResult<{lock_version_ty}> {{\n    \
             url::form_urlencoded::parse(body.as_ref())\n        \
             .filter(|(key, _)| key == \"lock_version\")\n        \
             .find_map(|(_, value)| value.parse::<{lock_version_ty}>().ok())\n        \
             .ok_or_else(|| AutumnError::bad_request_msg(\n            \
             \"missing or invalid lock_version: re-open the edit form and try again\",\n        \
             ))\n\
             }}\n"
        )
    });
    let (new_form_body, edit_form_body, form_for_helper) = if live_validation {
        // `new_form`, `edit_form` and both 422 re-render branches render from one
        // `Changeset<{Pascal}Form>` named `changeset`, so their markup cannot drift (#1124).
        let changeset_inputs = render_changeset_form_inputs(
            fields,
            "changeset",
            live_validation,
            &validated_fields,
            &reference_fields,
        );
        // The belongs_to `<select>` reads a request-time `{name}_options` binding, so the form
        // bodies load the options first (#1750), in a block around the `layout(...)` call so the
        // body splices into the GET handlers and the 422 branches unchanged.
        let mut option_loads = String::with_capacity(reference_fields.len() * 80);
        for f in &reference_fields {
            let name = &f.name;
            let _ = writeln!(
                option_loads,
                "        let {name}_options = {name}_select_options(&mut db).await?;"
            );
        }
        // The submit control is an `a11y::Button`, which requires an accessible name (#1706).
        let new_form_layout = format!(
            "{layout_fn}({new_title}, {cp_new}{flash_arg}, html! {{\n        \
             h1 {{ {new_heading} }}\n        \
             form action=(paths::create()) method=\"post\"{form_enctype} {{\n            \
             (csrf_input(csrf.as_ref(), csrf_field.as_ref()))\n            \
             (submit_token_input(submit_token.as_ref(), submit_field.as_ref()))\n{changeset_inputs}            \
             (autumn_web::a11y::Button::new({create_button}).submit())\n        \
             }}\n    \
             }})"
        );
        let edit_form_layout = format!(
            "{layout_fn}({edit_title_live}, {cp_edit}{flash_arg}, html! {{\n        \
             h1 {{ {edit_heading_live} }}\n        \
             {lock_conflict_banner}\
             {edit_current_attachment_markup}\
             form action=(paths::update(*id)) method=\"post\"{form_enctype} {{\n            \
             (csrf_input(csrf.as_ref(), csrf_field.as_ref()))\n            \
             (submit_token_input(submit_token.as_ref(), submit_field.as_ref()))\n{lock_version_hidden_input}{changeset_inputs}            \
             (autumn_web::a11y::Button::new({save_button}).submit())\n        \
             }}\n        \
             {delete_control}    \
             }})",
            delete_control = delete_control("*id"),
        );
        let (new_form_body, edit_form_body) = wrap_form_bodies(
            new_form_layout,
            edit_form_layout,
            &option_loads,
            &edit_attachment_url_binds,
            &resource_bind_form,
        );
        // These loaders fetch every referenced row, which suits a `<select>` but not labeling
        // one index page, so the index label map is built separately
        // (`render_index_reference_label_loads`).
        let option_loaders =
            render_reference_option_loaders(&display_reference_fields, db_ty, &reference_displays);
        (new_form_body, edit_form_body, option_loaders)
    } else {
        // Reference selects (#1135): load the options and pass them to the shared helper. As
        // above, the loads wrap the `layout(...)` call so the body splices in unchanged.
        let mut option_loads = String::new();
        let mut option_args = String::new();
        for f in &reference_fields {
            let name = &f.name;
            let _ = writeln!(
                option_loads,
                "        let {name}_options = {name}_select_options(&mut db).await?;"
            );
            let _ = write!(option_args, ", &{name}_options");
        }
        // `exclude_state_fields` exists only with a state-machine column: the create form keeps
        // it (initial state), the edit form drops it (transition-only) (#1326).
        let form_exclude_create = if has_state_machine { ", false" } else { "" };
        let form_exclude_edit = if has_state_machine { ", true" } else { "" };
        // With a lock column, edit passes the version to hide in the form; create has no row,
        // so it passes `None` (#1318).
        let form_lock_create = if lock_version.is_some() { ", None" } else { "" };
        // `exclude_parent_fk`: the flat forms keep the belongs_to select; only the nested inline
        // form drops it (#1323).
        let form_parent_fk = if nesting.is_some() { ", false" } else { "" };
        let form_lock_edit = if lock_version.is_some() {
            ", Some(lock_version_value)"
        } else {
            ""
        };
        let new_form_layout = format!(
            "{layout_fn}({new_title}, {cp_new}{flash_arg}, html! {{\n        \
             h1 {{ {new_heading} }}\n        \
             ({snake_name}_form_for({form_for_locale_arg}&changeset, paths::create(), {create_button_ref}, csrf.as_ref(), csrf_field.as_ref(), submit_token.as_ref(), submit_field.as_ref(){option_args}{form_exclude_create}{form_lock_create}{form_parent_fk}))\n    \
             }})"
        );
        let edit_form_layout = format!(
            "{layout_fn}({edit_title}, {cp_edit}{flash_arg}, html! {{\n        \
             h1 {{ {edit_heading} }}\n        \
             {lock_conflict_banner}\
             {edit_current_attachment_markup}\
             ({snake_name}_form_for({form_for_locale_arg}&changeset, paths::update({id_value_expr}), {save_button_ref}, csrf.as_ref(), csrf_field.as_ref(), submit_token.as_ref(), submit_field.as_ref(){option_args}{form_exclude_edit}{form_lock_edit}{form_parent_fk}))\n        \
             {delete_control}    \
             }})",
            delete_control = delete_control(&id_value_expr),
        );
        let (new_form_body, edit_form_body) = wrap_form_bodies(
            new_form_layout,
            edit_form_layout,
            &option_loads,
            &edit_attachment_url_binds,
            &resource_bind_form,
        );
        (
            new_form_body,
            edit_form_body,
            render_form_for_helper(
                pascal_name,
                snake_name,
                fields,
                labels,
                missing_reference_targets,
                lock_version.map(|_| lock_version_ty.as_str()),
                nesting.map(|n| n.fk.as_str()),
            ) + &render_reference_option_loaders(&reference_fields, db_ty, &reference_displays),
        )
    };
    let form_model_impl = render_form_model_impl(pascal_name);

    // A `unique` violation becomes an inline changeset error via `Changeset::from_errors`,
    // shown like a validation failure (#1032).
    let unique_constraints_const = if unique_fields.is_empty() {
        String::new()
    } else {
        render_unique_constraints_const(plural, &unique_fields, all_fields)
    };

    // "has already been taken" is view text (#1349). Under `--i18n` it cannot come from the
    // `UNIQUE_CONSTRAINTS` const, which has no request and so no locale; it is looked up where
    // the changeset error is built. One key serves every column. Recorded only with a unique
    // column: an `en.ftl` key no view references fails `autumn i18n check --strict`.
    let (unique_message_binding, unique_message_expr) = if unique_fields.is_empty() {
        ("message", "message.to_string()".to_owned())
    } else {
        (
            if labels.enabled() {
                "_message"
            } else {
                "message"
            },
            labels.expr(
                "common.error.taken",
                "has already been taken",
                "message.to_string()",
                &[],
            ),
        )
    };

    let create_insert_block = if !unique_fields.is_empty() {
        // `{blob_cleanup}` (empty without attachments) deletes the just-saved blobs on each
        // early return (#1872).
        format!(
            "let result: AutumnResult<()> = async {{\n        \
             {create_stmt}\n        \
             Ok(())\n    \
             }}.await;\n    \
             if let Err(err) = result {{\n        \
             if let Some((field, {unique_message_binding})) = autumn_web::error::unique_violation_field(&err, UNIQUE_CONSTRAINTS) {{\n            \
             let mut errors = std::collections::HashMap::new();\n            \
             errors.insert(field.to_string(), vec![{unique_message_expr}]);\n            \
             let changeset = Changeset::from_errors(changeset.into_inner(), errors);\n            \
             {blob_cleanup}return Ok((autumn_web::reexports::http::StatusCode::UNPROCESSABLE_ENTITY, {new_form_body}).into_response());\n        \
             }}\n        \
             {blob_cleanup}return Err(err);\n    \
             }}\n    \
             flash.success({flash_created}).await;\n    \
             Ok(autumn_web::Redirect::to(&paths::index()).into_response())"
        )
    } else if has_attachments {
        // The DB write can still fail after the blob save, so clean up first (#1872).
        format!(
            "let result: AutumnResult<()> = async {{\n        \
             {create_stmt}\n        \
             Ok(())\n    \
             }}.await;\n    \
             if let Err(err) = result {{\n        \
             {blob_cleanup}return Err(err);\n    \
             }}\n    \
             flash.success({flash_created}).await;\n    \
             Ok(autumn_web::Redirect::to(&paths::index()).into_response())"
        )
    } else {
        format!(
            "{create_stmt}\n    \
             flash.success({flash_created}).await;\n    \
             Ok(autumn_web::Redirect::to(&paths::index()).into_response())"
        )
    };
    // Create has no row yet, so it uses the context-only `authorize_create` (#1125).
    let authz_create_call = if authorize {
        format!(
            "autumn_web::authorization::authorize_create::<{pascal_name}>({create_update_state_expr}, &session).await?;\n    "
        )
    } else {
        String::new()
    };
    let create_fn = format!(
        "/// `POST /{plural}` — validate the submission and create a {snake_name},\n\
         /// or re-render the form at 422 with inline errors and preserved input.\n\
         #[secured]\n\
         #[post(\"/{plural}\")]\n\
         pub async fn create({create_signature}) -> AutumnResult<autumn_web::reexports::axum::response::Response> {{\n    \
         use autumn_web::reexports::axum::response::IntoResponse as _;\n    \
         {authz_create_call}\
         {form_decode_block}\n    \
         let changeset = {changeset_build};\n    \
         if !changeset.is_valid() {{\n        \
         {blob_cleanup}return Ok((autumn_web::reexports::http::StatusCode::UNPROCESSABLE_ENTITY, {new_form_body}).into_response());\n    \
         }}\n    \
         {create_new_block}\n    \
         {create_insert_block}\n\
         }}\n"
    );

    // What `update` does when its `UPDATE` matched no rows. Without a lock column the row is
    // gone: 404. With a `lock_version` guard (#1318) the handler re-reads the row:
    //
    //   * still there: a concurrent editor committed a newer version. Re-render the edit body
    //     at 409 with the submitted values and the row's current version. Carrying the stale
    //     version forward would make every resubmit lose the same race.
    //   * gone: 404.
    //
    // The re-read row is re-authorized: a record policy can depend on mutable row data, so
    // the concurrent write may have moved the row out of this actor's reach.
    let conflict_reauthz = if authorize {
        format!(
            "            autumn_web::authorization::authorize::<{pascal_name}>({create_update_state_expr}, &session, \"update\", &current).await?;\n"
        )
    } else {
        String::new()
    };
    let update_zero_rows_block = |blob_cleanup: &str, id_expr: &str| -> String {
        let not_found = format!(
            "{blob_cleanup}return Err(AutumnError::not_found_msg(format!(\n            \
             \"{pascal_name} with id {{}} not found\", {id_expr}\n        \
             )));"
        );
        if lock_version.is_none() {
            return not_found;
        }
        format!(
            "{blob_cleanup}let current: Option<{pascal_name}> = {plural}::table\n            \
             .{find_expr}\n            \
             .select({pascal_name}::as_select())\n            \
             .first(&mut *db)\n            \
             .await\n            \
             .optional()?;\n        \
             if let Some(current) = current {{\n            \
             // Lost the race: re-render this author's edits over the row as it\n            \
             // now stands, so nothing they typed is thrown away.\n\
             {conflict_reauthz}            \
             let lock_version_value = current.lock_version;\n            \
             let lock_conflict = true;\n            \
             return Ok((autumn_web::reexports::http::StatusCode::CONFLICT, {edit_form_body}).into_response());\n        \
             }}\n        \
             {not_found}"
        )
    };

    // A slug field is always `unique` (#1260), so a slug scaffold always takes this branch.
    // The branches below hard-code `*id`, which is safe only because of that.
    let update_apply_block = if !unique_fields.is_empty() {
        // `{blob_cleanup}` (empty without attachments) deletes the just-saved blobs on the
        // 422, DB-error and not-found returns (#1872).
        format!(
            "let result: AutumnResult<usize> = async {{\n        \
             {update_stmt}\n        \
             Ok(updated)\n    \
             }}.await;\n    \
             let updated = match result {{\n        \
             Ok(updated) => updated,\n        \
             Err(err) => {{\n            \
             if let Some((field, {unique_message_binding})) = autumn_web::error::unique_violation_field(&err, UNIQUE_CONSTRAINTS) {{\n                \
             let mut errors = std::collections::HashMap::new();\n                \
             errors.insert(field.to_string(), vec![{unique_message_expr}]);\n                \
             let changeset = Changeset::from_errors(changeset.into_inner(), errors);\n                \
             {blob_cleanup}return Ok((autumn_web::reexports::http::StatusCode::UNPROCESSABLE_ENTITY, {edit_form_body}).into_response());\n            \
             }}\n            \
             {blob_cleanup}return Err(err);\n        \
             }}\n    \
             }};\n    \
             if updated == 0 {{\n        \
             {zero_rows}\n    \
             }}\n    \
             flash.success({flash_updated}).await;\n    \
             Ok(autumn_web::Redirect::to(&paths::show({update_redirect_expr})).into_response())",
            zero_rows = update_zero_rows_block(blob_cleanup, &id_value_expr),
        )
    } else if has_attachments {
        // The write and the not-found guard both return after the blob save, so clean up
        // first (#1872).
        format!(
            "let result: AutumnResult<usize> = async {{\n        \
             {update_stmt}\n        \
             Ok(updated)\n    \
             }}.await;\n    \
             let updated = match result {{\n        \
             Ok(updated) => updated,\n        \
             Err(err) => {{\n            \
             {blob_cleanup}return Err(err);\n        \
             }}\n    \
             }};\n    \
             if updated == 0 {{\n        \
             {zero_rows}\n    \
             }}\n    \
             flash.success({flash_updated}).await;\n    \
             Ok(autumn_web::Redirect::to(&paths::show(*id)).into_response())",
            zero_rows = update_zero_rows_block(blob_cleanup, "*id"),
        )
    } else {
        format!(
            "{update_stmt}\n    \
             if updated == 0 {{\n        \
             {zero_rows}\n    \
             }}\n    \
             flash.success({flash_updated}).await;\n    \
             Ok(autumn_web::Redirect::to(&paths::show(*id)).into_response())",
            zero_rows = update_zero_rows_block("", "*id"),
        )
    };
    // Load the row and authorize before any write, so a forbidden actor is denied before
    // anything changes (#1125, #1830).
    let load_current_stmt = |binding: &str| -> String {
        if live && !sharded {
            format!(
                "let {binding}: {pascal_name} = repo.find_by_id(*id).await?\n        \
                 .ok_or_else(|| AutumnError::not_found_msg(format!(\"{pascal_name} with id {{}} not found\", *id)))?;\n    "
            )
        } else if sharded {
            format!(
                "let {binding}: {pascal_name} = Pg{pascal_name}Repository::from_shard(&db).find_by_id(*id).await?\n        \
                 .ok_or_else(|| AutumnError::not_found_msg(format!(\"{pascal_name} with id {{}} not found\", *id)))?;\n    "
            )
        } else {
            format!(
                "let {binding}: {pascal_name} = {plural}::table\n        \
                 .{find_expr}\n        \
                 .select({pascal_name}::as_select())\n        \
                 .first(&mut *db)\n        \
                 .await\n        \
                 .map_err(AutumnError::not_found)?;\n    "
            )
        }
    };
    // On the attachment path `update` loads `current` after parsing multipart and authorizes
    // there (`authz_attachment_update`), so it gets no preamble.
    let authz_update_preamble = if authorize && !has_attachments {
        format!(
            "{load}autumn_web::authorization::authorize::<{pascal_name}>({state}, &session, \"update\", &current).await?;\n    ",
            load = load_current_stmt("current"),
            state = create_update_state_expr,
        )
    } else {
        String::new()
    };
    // Destroy has no form body, so it always loads and authorizes up front. It passes
    // `edit_destroy_state_expr`: `destroy` takes the full `State` pair even with attachments.
    let authz_destroy_preamble = if authorize {
        format!(
            "{load}autumn_web::authorization::authorize::<{pascal_name}>({state}, &session, \"delete\", &current).await?;\n    ",
            load = load_current_stmt("current"),
            state = edit_destroy_state_expr,
        )
    } else {
        String::new()
    };
    let authz_edit_call = if authorize {
        format!(
            "autumn_web::authorization::authorize::<{pascal_name}>({edit_destroy_state_expr}, &session, \"edit\", &row).await?;\n    "
        )
    } else {
        String::new()
    };
    // Seed the edit body's bindings from the hidden `lock_version` (#1318). The 409 branch
    // rebinds them; the 422 branches keep them, so the next submit still races against the
    // row the author opened.
    let update_lock_version_preamble = lock_version.map_or_else(String::new, |_| {
        "let expected_lock_version = parse_lock_version(&body)?;\n    \
         let lock_version_value = expected_lock_version;\n    \
         let lock_conflict = false;\n    "
            .to_owned()
    });
    let update_doc_locking = if lock_version.is_some() {
        "/// Optimistic locking (issue #1318): the `UPDATE` is guarded by the\n\
         /// `lock_version` the edit form was rendered against, so a submit that\n\
         /// lost a race to a concurrent editor matches zero rows and re-renders\n\
         /// the form at 409 instead of silently overwriting their work.\n"
    } else {
        ""
    };
    let update_fn = format!(
        "/// `POST /{plural}/{{{id_url_segment}}}/update` — validate and apply form data to a row,\n\
         /// or re-render the edit form at 422 with inline errors and preserved input.\n\
         /// Uses column-by-column `diesel::update().set(...)` (same convention as\n\
         /// `examples/todo-app`) so we don't need `AsChangeset` on `New{pascal_name}`.\n\
         {update_doc_locking}\
         #[secured]\n\
         #[post(\"/{plural}/{{{id_url_segment}}}/update\")]\n\
         pub async fn update(\n    \
         {update_signature}\n\
         ) -> AutumnResult<autumn_web::reexports::axum::response::Response> {{\n    \
         use autumn_web::reexports::axum::response::IntoResponse as _;\n    \
         {authz_update_preamble}\
         {update_lock_version_preamble}\
         {form_decode_block}\n    \
         {update_load_and_authorize_block}\
         let changeset = {changeset_build};\n    \
         if !changeset.is_valid() {{\n        \
         {blob_cleanup}return Ok((autumn_web::reexports::http::StatusCode::UNPROCESSABLE_ENTITY, {edit_form_body}).into_response());\n    \
         }}\n    \
         {update_new_block}\n    \
         {update_apply_block}\n\
         }}\n"
    );

    // ── Bulk select and delete-selected (#1312) ─────────────────────────────
    //
    // The bulk-select form struct, emitted only behind the bulk gate.
    let bulk_ids_parser = if bulk_delete_enabled {
        "\n/// Most rows one bulk submit may touch.\n\
         ///\n\
         /// The checkboxes come from a single rendered page, so a real selection is\n\
         /// page-sized; this cap only bites on a hand-crafted body. Without it the\n\
         /// selection is bounded solely by the request-size limit (32 MiB by\n\
         /// default), which is room for over a million ids — enough that even the\n\
         /// chunked pre-flight below would issue a long run of sequential `SELECT`s,\n\
         /// holding a pooled connection the whole time, for a batch that may match\n\
         /// no rows at all.\n\
         const MAX_BULK_IDS: usize = 5000;\n\
         \n\
         /// The bulk-select checkboxes of the index list.\n\
         ///\n\
         /// The checkboxes submit `ids=1&ids=2`. Some clients send `ids[]=1`.\n\
         /// The framework form decoder puts each repeated key into the `Vec`.\n\
         #[derive(serde::Deserialize)]\n\
         struct BulkSelection {\n    \
         #[serde(default, alias = \"ids[]\")]\n    \
         ids: Vec<i64>,\n\
         }\n"
    } else {
        ""
    };
    // `POST /{plural}/bulk_delete`, emitted right after `index` so the list and its bulk action
    // read together.
    let bulk_delete_fn = if bulk_delete_enabled {
        // Same `State` + `Session` pair `destroy` takes when policy wiring is on.
        let authz_params = if authorize {
            format!("{edit_destroy_authz_params},")
        } else {
            String::new()
        };
        // A soft-deleted row is hidden from the list, so keep it out of the selection too, as
        // `destroy` does. The trailing indent aligns the chained call inside the chunk loop.
        let soft_delete_filter = if soft_delete {
            format!(".filter({plural}::deleted_at.is_null())\n            ")
        } else {
            String::new()
        };
        let allowed_block = if authorize {
            format!(
                "    let mut allowed: Vec<i64> = Vec::with_capacity(rows.len());\n    \
                 for row in &rows {{\n        \
                 // A row the actor may not delete is dropped from the batch instead of\n        \
                 // failing the request: answering differently for \"not yours\" than for\n        \
                 // \"not selected\" would turn this endpoint into an existence oracle.\n        \
                 if autumn_web::authorization::authorize::<{pascal_name}>({edit_destroy_state_expr}, &session, \"delete\", row)\n            \
                 .await\n            \
                 .is_ok()\n        \
                 {{\n            \
                 allowed.push(row.id);\n        \
                 }}\n    \
                 }}\n"
            )
        } else {
            "    let allowed: Vec<i64> = rows.iter().map(|row| row.id).collect();\n".to_owned()
        };
        format!(
            "\n\n/// `POST /{plural}/bulk_delete` — delete every selected row in one submit.\n\
             ///\n\
             /// Reads the index list's repeated `ids` checkboxes into `BulkSelection`\n\
             /// (the `ids[]` spelling works too). A malformed body and an empty\n\
             /// selection each redirect back with a flash — a list-write endpoint\n\
             /// never 400s on bad params. The delete itself routes\n\
             /// through the repository's `delete_many`, so soft-delete, model hooks, and\n\
             /// `dependent(...)` cascades all apply exactly as they do for the single-row\n\
             /// `destroy`; a `dependent(restrict)` violation aborts the whole batch with a\n\
             /// 409 and rolls back.\n\
             #[secured]\n\
             #[post(\"/{plural}/bulk_delete\")]\n\
             pub async fn bulk_delete(\n    \
             {locale_param}flash: Flash,{authz_params}\n    \
             repo: Pg{pascal_name}Repository,\n    \
             mut db: {db_ty},\n    \
             body: Bytes,\n\
             ) -> AutumnResult<autumn_web::Redirect> {{\n    \
             // Refuse an oversized selection outright rather than truncating it: a\n    \
             // silently partial destructive batch is worse than a refused one. Like\n    \
             // the empty case this redirects with a flash instead of 400ing. The\n    \
             // count runs before the decode and stops one past the cap, so a\n    \
             // crafted body never allocates a body's worth of ids.\n    \
             let submitted = url::form_urlencoded::parse(&body)\n        \
             .filter(|(key, _)| key == \"ids\" || key == \"ids[]\")\n        \
             .take(MAX_BULK_IDS + 1)\n        \
             .count();\n    \
             if submitted > MAX_BULK_IDS {{\n        \
             flash\n            \
             .error({flash_bulk_cap})\n            \
             .await;\n        \
             return Ok(autumn_web::Redirect::to(&paths::index()));\n    \
             }}\n    \
             // A body that does not decode (a non-integer id, a mixed `ids` and\n    \
             // `ids[]` spelling) gets a flash, not a 400: a list-write endpoint\n    \
             // never 400s on bad params.\n    \
             let Ok(BulkSelection {{ mut ids }}) =\n        \
             autumn_web::form::from_urlencoded::<BulkSelection>(&body)\n    \
             else {{\n        \
             flash.error({flash_bad_selection}).await;\n        \
             return Ok(autumn_web::Redirect::to(&paths::index()));\n    \
             }};\n    \
             // Collapse repeats so the same row is never queued twice. A\n    \
             // `HashSet` keeps this O(n); the `Vec` keeps the submitted order.\n    \
             let mut seen: std::collections::HashSet<i64> = std::collections::HashSet::new();\n    \
             ids.retain(|id| seen.insert(*id));\n    \
             if ids.is_empty() {{\n        \
             flash.info({flash_none_selected}).await;\n        \
             return Ok(autumn_web::Redirect::to(&paths::index()));\n    \
             }}\n    \
             // Chunk the pre-flight the way the repository chunks its own id\n    \
             // queries. `eq_any` binds one parameter per id, and this reads a raw\n    \
             // body rather than a page-sized selection, so a crafted POST can carry\n    \
             // far more ids than a backend's placeholder ceiling\n    \
             // (`autumn_web::repository::MAX_BIND_PARAMS` — 32766 on SQLite). A\n    \
             // single `eq_any` would then fail the request outright with \"too many\n    \
             // SQL variables\", never reaching the already-chunked `delete_many`.\n    \
             // Grown from what the database actually returns, never sized from\n    \
             // `ids.len()`: that count comes straight off the request body, so\n    \
             // pre-allocating from it would let a body full of ids that match no\n    \
             // row reserve memory for rows that do not exist.\n    \
             let mut rows: Vec<{pascal_name}> = Vec::new();\n    \
             for chunk in ids.chunks(1000) {{\n        \
             let mut batch: Vec<{pascal_name}> = {plural}::table\n            \
             .filter({plural}::id.eq_any(chunk))\n            \
             {soft_delete_filter}.select({pascal_name}::as_select())\n            \
             .load(&mut *db)\n            \
             .await?;\n        \
             rows.append(&mut batch);\n    \
             }}\n    \
             // Release the `Db` extractor's connection before `delete_many` checks out\n    \
             // its own. `Db` acquires eagerly at extraction and holds until dropped —\n    \
             // not just for the `&mut *db` borrow above — so keeping it alive here would\n    \
             // make this handler hold two connections at once: an unconditional stall on\n    \
             // a pool of one, and a deadlock once enough requests are in the handler\n    \
             // together on any pool size.\n    \
             drop(db);\n\
             {allowed_block}    \
             repo.delete_many(&allowed).await?;\n    \
             flash.success({flash_bulk_deleted}).await;\n    \
             Ok(autumn_web::Redirect::to(&paths::index()))\n\
             }}"
        )
    } else {
        String::new()
    };

    let form_struct = &model_form.form_struct;
    let into_new_fn = &model_form.into_new_fn;
    let from_row_impl = &model_form.from_row_impl;
    let parse_datetime_helper = &model_form.datetime_helper;
    // `\x` + hex helpers (#2330): the encoder serves the form and the export, the decoder only
    // the form. Each is emitted only where used: an unused `fn` warns `dead_code` in the app.
    let form_has_bytea = fields.iter().any(|f| f.kind == FieldKind::Bytea);
    let export_has_bytea = export_enabled
        && all_fields
            .iter()
            .any(|f| f.kind == FieldKind::Bytea && !f.is_encrypted());
    let mut bytea_helpers = String::new();
    if form_has_bytea || export_has_bytea {
        bytea_helpers.push('\n');
        bytea_helpers.push_str(BYTEA_HEX_TO_FN);
    }
    if form_has_bytea {
        bytea_helpers.push('\n');
        bytea_helpers.push_str(BYTEA_HEX_FROM_FN);
    }

    // The live (SSE) index keeps a `<ul>`: `LiveFragment` renders `li` and `insert_swap()`
    // appends to `#{plural}-list`, so a `<table>` would receive `<li>`s, which is invalid
    // HTML. Non-live variants use `data_table`.
    let li_render = if live {
        format!(
            r#"li id=(format!("{snake_name}-{{}}", row.id)) {{ a href=(paths::show(row.id)) {{ "{pascal_name} #{{}}" (row.id) }} }}"#
        )
    } else {
        String::new() // unused in the non-live path
    };

    let live_ul_render = if live {
        format!(
            r#"@if page_req.page() == 1 {{
            ul id="{plural}-list" hx-ext="sse" sse-connect=(paths::events()) sse-swap="message" hx-swap="none" {{
                @for row in &page_data.content {{
                    {li_render}
                }}
            }}
        }} @else {{
            ul id="{plural}-list" {{
                @for row in &page_data.content {{
                    {li_render}
                }}
            }}
        }}"#
        )
    } else {
        String::new()
    };

    // The `CsvSchema` impl and `GET /{plural}/export.csv` (#1315), emitted after the index they
    // export. The impl sits beside its only consumer so the whole feature is gated in one
    // place; move it to the model module if a second consumer appears.
    let export_csv_fn = if export_enabled {
        let schema_impl = render_csv_schema_impl(pascal_name, all_fields);
        // Mirror the index: the owner-scoped one is `#[secured]` and scopes to the
        // `PolicyContext` owner; the plain one does neither. One count-free read, so the file
        // comes from one snapshot (#2185).
        let (secured_attr, authz_params, owner_let, rows_call) = if owner_scoped_standard {
            (
                "#[secured]\n",
                format!("{authz_params_full},"),
                "    let ctx = autumn_web::authorization::PolicyContext::from_request(&state, &session).await;\n    \
                 let owner_id = ctx.user_id_i64().unwrap_or(-1);\n",
                "list_scoped_rows(owner_id, &list_query, MAX_EXPORT_ROWS + 1)",
            )
        } else {
            (
                "",
                String::new(),
                "",
                "list_rows(&list_query, MAX_EXPORT_ROWS + 1)",
            )
        };
        // Laid out as rustfmt lays it out. The scoped chain is longer than
        // `chain_width` (60), so it always breaks at each call. The plain chain is
        // shorter: it stays on one line when that fits in 100 columns, and else
        // moves below the `=`.
        let head = format!("let mut rows: Vec<{pascal_name}> =");
        let rows_let = if owner_scoped_standard {
            format!("{head} repo\n        .{rows_call}\n        .await?;")
        } else if 4 + head.len() + " repo.".len() + rows_call.len() + ".await?;".len() <= 100 {
            format!("{head} repo.{rows_call}.await?;")
        } else {
            format!("{head}\n        repo.{rows_call}.await?;")
        };
        // The search box (#1319) swaps results in without pushing a URL, so the export never
        // sees the search term; the emitted docs say so. Built with `format!`: the outer
        // `format!` does not expand a `{plural}` inside an already-substituted value.
        let search_note = if search_enabled {
            format!(
                "///\n\
                 /// NOT included: the `/{plural}/search` term. `ListQuery` carries sort\n\
                 /// and column filters, not a full-text query, and the search box swaps\n\
                 /// its results in without changing the URL — so a search on screen does\n\
                 /// not narrow this download.\n\
                 ///\n\
                 /// The index therefore renders its \"Export CSV\" link INSIDE the\n\
                 /// `#{plural}-search-results` container, not beside \"New …\": the swap\n\
                 /// that shows search results removes the link along with the rows it\n\
                 /// described. Left outside, it would survive the swap still pointing\n\
                 /// here, and a user who had narrowed the list would download the rows\n\
                 /// they just excluded. If you move that link back out to page\n\
                 /// furniture, wire `q` through to this handler in the same change.\n\
                 ///\n\
                 /// To offer an export of searched rows, take `q` here and call the\n\
                 /// repository's `search_page`, then render a link carrying the term\n\
                 /// from the search fragment as well as the index.\n"
            )
        } else {
            String::new()
        };
        let scope_note = if owner_scoped_standard {
            "///\n\
             /// Rows are read through the repository's OWNER-SCOPED `list_scoped_rows`,\n\
             /// which applies the same owner filter as the index's `list_scoped`. This\n\
             /// handler never calls an unscoped read, so the download can never contain\n\
             /// another user's rows.\n"
        } else {
            ""
        };
        format!(
            "{schema_impl}\n\
             /// The most rows one `GET /{plural}/export.csv` will return.\n\
             ///\n\
             /// The handler reads one row PAST this, so it can tell a full export\n\
             /// from a truncated one. It removes that row before it writes the CSV.\n\
             ///\n\
             /// This bounds the ROW COUNT, which bounds memory only as far as your\n\
             /// widest row: the response is collected in memory before it is sent, so\n\
             /// a model with an unbounded `Text` column can still build a large body\n\
             /// here. Put a `{{max}}` length on such columns, lower this constant, or —\n\
             /// for a genuinely unbounded export — stream the rows straight into\n\
             /// the response body with `Download::from_stream` instead of collecting\n\
             /// them first.\n\
             const MAX_EXPORT_ROWS: usize = 10_000;\n\n\
             /// `GET /{plural}/export.csv` — the list view as an RFC 4180 CSV download.\n\
             ///\n\
             /// Honours the SAME allowlisted `?sort=`/`?filter[col]=` params as `index`\n\
             /// (the shared [`ListQuery`] extractor), so the file matches the filtered\n\
             /// view the \"Export CSV\" link was clicked from rather than the whole\n\
             /// table. `?page=`/`?size=` are ignored on purpose: an export spans every\n\
             /// page of the current filter.\n\
             ///\n\
             /// Rows come from ONE repository read, capped at `MAX_EXPORT_ROWS` plus\n\
             /// one row to detect truncation. One statement reads one snapshot, so a\n\
             /// row inserted or deleted during the export cannot appear twice or go\n\
             /// missing. If you set `database.statement_timeout`, the whole read must\n\
             /// finish in that time. `Content-Type`, `Content-Disposition` and\n\
             /// `Content-Length` come from `Download`, which infers `text/csv` from the\n\
             /// `.csv` filename and sanitizes the name.\n\
             ///\n\
             /// COST, not row-set, is why this carries a `#[throttle]` the index does\n\
             /// not. One export loads up to `MAX_EXPORT_ROWS` rows and builds the whole\n\
             /// file in memory. One index page loads up to `MAX_PAGE_SIZE` rows. On a\n\
             /// large table, lower `MAX_EXPORT_ROWS`, tighten this throttle, or put the\n\
             /// route behind auth.\n\
             ///\n\
             /// The limit applies per client address and is independent of\n\
             /// `security.rate_limit.enabled` (that flag governs the GLOBAL limiter);\n\
             /// raise it freely for an internal back-office.\n\
             ///\n\
             /// AUTHORIZATION is the index's, not `show`'s: like the index, this lists\n\
             /// rows without calling `authorize(.., \"show\", &row)` per record. If you\n\
             /// tighten `can_show` in the generated policy so some rows are hidden on\n\
             /// their detail page, filter them out of BOTH the index query and this\n\
             /// one — a per-row rule the list path does not apply is not enforced.\n\
             {search_note}{scope_note}{secured_attr}\
             #[get(\"/{plural}/export.csv\")]\n\
             #[autumn_web::throttle(limit = 6, per = \"1m\", key = \"ip\")]\n\
             pub async fn export_csv(\n    \
             list_query: ListQuery,{authz_params}\n    \
             repo: Pg{pascal_name}Repository,\n\
             ) -> AutumnResult<autumn_web::reexports::axum::response::Response> {{\n    \
             use autumn_web::reexports::axum::response::IntoResponse as _;\n\
             {default_sort_let}{owner_let}    \
             // One row past the cap: a set of exactly MAX_EXPORT_ROWS rows then does\n    \
             // not look truncated, and a larger set does.\n    \
             {rows_let}\n    \
             // Truncate rather than fail: a partial spreadsheet beats a 500. But a\n    \
             // SILENTLY partial one is a trap for anyone exporting to reconcile, so\n    \
             // say so twice — once in the log for the operator, once in a response\n    \
             // header the client can see. Narrow the filter, or raise\n    \
             // `MAX_EXPORT_ROWS`. (A marker row inside the CSV is not an option: it\n    \
             // would parse as data.)\n    \
             let truncated = rows.len() > MAX_EXPORT_ROWS;\n    \
             if truncated {{\n        \
             autumn_web::reexports::tracing::warn!(\n            \
             cap = MAX_EXPORT_ROWS,\n            \
             rows = rows.len(),\n            \
             \"{plural} CSV export hit MAX_EXPORT_ROWS; the download is truncated\"\n        \
             );\n        \
             rows.truncate(MAX_EXPORT_ROWS);\n    \
             }}\n    \
             let mut body: Vec<u8> = Vec::new();\n    \
             autumn_web::data::csv::export_csv(rows, &mut body)?;\n    \
             let mut response = autumn_web::download::Download::from_bytes(body)\n        \
             .filename(\"{plural}.csv\")\n        \
             .into_response();\n    \
             if truncated {{\n        \
             response.headers_mut().insert(\n            \
             \"x-export-truncated\",\n            \
             autumn_web::reexports::http::HeaderValue::from_static(\"true\"),\n        \
             );\n    \
             }}\n    \
             Ok(response)\n\
             }}\n"
        )
    } else {
        String::new()
    };

    // CSV import (#1393): upload form, dry-run preview, commit. Gated like the export, since
    // both go through the one `CsvSchema` impl.
    let csv_import_fn = if import_enabled {
        // The import writes rows, so it authorizes as `create` does, with `authorize_create`.
        // It has no `state:` wrapper of its own, so it takes the full extractor pair.
        let (authz_params, authz_call) = if authorize {
            (
                format!("{authz_params_full},"),
                format!(
                    "autumn_web::authorization::authorize_create::<{pascal_name}>(&state, &session).await?;\n    "
                ),
            )
        } else {
            (String::new(), String::new())
        };
        // The filter `render_csv_schema_impl` uses for `csv_text_cell`: an encrypted column is
        // not exported at all.
        let text_columns: Vec<&str> = all_fields
            .iter()
            .filter(|f| !f.is_encrypted() && csv_kind_is_text(f.kind))
            .map(|f| f.name.as_str())
            .collect();
        // Columns `{Pascal}Form` carries, which the import can set. An `Attachment` is not: a
        // storage key in a cell is not a file. `Bytea` is: the export writes `\x` + hex and the
        // form decodes it (#2330).
        //
        // `ignored_columns` is every exported column the form cannot set (`id`, `created_at`,
        // attachments, columns dropped from the form). It is computed as a difference so it
        // tracks the form's exclusions. The upload page names these columns, the report flags
        // them via `CSV_DISCARDED_COLUMNS`, and `csv_required_columns()` omits them.
        let form_carried: BTreeSet<&str> = fields
            .iter()
            .filter(|f| !f.kind.is_attachment())
            .map(|f| f.name.as_str())
            .collect();
        let mut ignored_columns: Vec<&str> = vec!["id"];
        ignored_columns.extend(
            all_fields
                .iter()
                .filter(|f| !f.is_encrypted() && !form_carried.contains(f.name.as_str()))
                .map(|f| f.name.as_str()),
        );
        ignored_columns.push("created_at");
        // The complement of `ignored_columns` within `csv_columns()`, from the same
        // `form_carried` set so the two lists cannot disagree.
        let settable_columns: Vec<&str> = all_fields
            .iter()
            .filter(|f| !f.is_encrypted() && form_carried.contains(f.name.as_str()))
            .map(|f| f.name.as_str())
            .collect();
        // Each boolean column, with whether a blank cell means `false`: true when non-nullable
        // (an unchecked checkbox), false when nullable (a blank is NULL).
        let bool_columns: Vec<(&str, bool)> = all_fields
            .iter()
            .filter(|f| f.kind == FieldKind::Bool && !f.is_encrypted())
            .map(|f| (f.name.as_str(), !f.nullable))
            .collect();
        render_csv_import_section(
            pascal_name,
            plural,
            snake_name,
            layout_fn,
            &cp(&format!("/{plural}/import")),
            flash_arg,
            &authz_params,
            &authz_call,
            &text_columns,
            &ignored_columns,
            &settable_columns,
            &bool_columns,
            labels,
        )
    } else {
        String::new()
    };

    // The trash view and its Restore/Purge handlers (#1332): the index list, filtered to the
    // rows `destroy` marked deleted.
    let trash_section = if trash_enabled {
        // The trash table's own columns, not the index's:
        //
        //   * `use_label_maps = false`: references render the raw foreign key, so the handler
        //     needs no `Db` extractor just for label loads;
        //   * `sortable = false`: the `only_deleted` scope orders `id DESC` and takes no sort,
        //     so a sortable header would only reload the same list.
        //
        // Rebound as `mut` so the two trash-only columns can be pushed after it.
        let trash_columns = render_columns_vec(
            backend,
            pascal_name,
            snake_name,
            fields,
            &reference_displays,
            false,
            route_key_field,
            false,
            labels,
        )
        .replacen("    let columns:", "    let mut columns:", 1);
        // Restore and Purge authorize with `destroy`'s `"delete"` action: moving a row in or out
        // of the trash is the same authority, and `Policy::can` fails closed on an unknown
        // action, so a new "restore" action would deny every request on a hand-written policy.
        let trash_authz_params = if authorize {
            format!("{edit_destroy_authz_params},")
        } else {
            String::new()
        };
        let trash_authz_call = if authorize {
            format!(
                "    autumn_web::authorization::authorize::<{pascal_name}>({edit_destroy_state_expr}, &session, \"delete\", &row).await?;\n"
            )
        } else {
            String::new()
        };
        // The guard load both handlers share; the row must be in the trash:
        //
        //   * the repository's `purge(id)` deletes whatever row has that id, so without this
        //     filter a crafted POST would hard-delete a live row;
        //   * a row not in the trash cannot be restored, so both handlers answer 404;
        //   * the loaded row is what the record policy authorizes against.
        //
        // Both handlers then `drop(db)` before the repository call checks out its own
        // connection: holding two at once stalls a pool of one.
        let trash_guard_load = format!(
            "    let row: {pascal_name} = {plural}::table\n        \
             .{find_expr}\n        \
             .filter({plural}::deleted_at.is_not_null())\n        \
             .select({pascal_name}::as_select())\n        \
             .first(&mut *db)\n        \
             .await\n        \
             .map_err(AutumnError::not_found)?;\n"
        );
        let cp_trash = cp(&format!("/{plural}/trash"));
        let deleted_at_header = title_case("deleted_at");
        // The trash view's own strings (#1349).
        //
        // The two extra `Column` headers need `let` bindings: `Column<'a, T>` borrows its
        // header, so an inline `&t!(…)` would be a temporary dropped after the
        // `insert`/`push` (E0716). The bindings go before the `columns` vec, since locals drop
        // in reverse declaration order (E0597).
        let (deleted_at_header_expr, actions_header_expr, trash_label_binds) = if labels.enabled() {
            (
                "&l_trash_deleted_at".to_owned(),
                "&l_trash_actions".to_owned(),
                format!(
                    "    let l_trash_deleted_at = {};\n    let l_trash_actions = {};\n",
                    labels.lit("common.field.deleted_at", &deleted_at_header),
                    labels.lit("common.actions", "Actions"),
                ),
            )
        } else {
            (
                format!("\"{deleted_at_header}\""),
                "\"Actions\"".to_owned(),
                String::new(),
            )
        };
        let purge_title_expr = labels.expr(
            &format!("{snake_name}.purge.confirm"),
            &format!("Permanently delete {snake_name} {{ $id }}?"),
            &format!(
                "format!(\"Permanently delete {snake_name} {{}}?\", {route_key_display_expr})"
            ),
            &[("id", &format!("&({route_key_display_expr}).to_string()"))],
        );
        let purge_warning = labels.markup(
            "common.purge.warning",
            "This action cannot be undone. Restore it instead if you might need it later.",
        );
        let (purge_cancel_bind, purge_cancel) = if labels.enabled() {
            (
                format!(
                    "let purge_cancel = {};\n        ",
                    labels.lit("common.cancel", "Cancel")
                ),
                "\n            .cancel_label(&purge_cancel)".to_owned(),
            )
        } else {
            (String::new(), String::new())
        };
        let restore_button = labels.lit("common.restore", "Restore");
        let purge_button = labels.lit_ref("common.purge", "Purge");
        let trash_title = labels.lit_ref(
            &format!("{snake_name}.trash.title"),
            &format!("{pascal_name} trash"),
        );
        let trash_heading = labels.markup(
            &format!("{snake_name}.trash.heading"),
            &format!("Deleted {pascal_name}s"),
        );
        let trash_empty = labels.lit_ref("common.trash.empty", "Trash is empty.");
        format!(
            r#"

/// `GET /{plural}/trash` — the Trash view for soft-deleted {snake_name}s (issue #1332).
///
/// Lists the rows the delete button marked deleted, read through the
/// repository's generated `page_only_deleted` — the paginated form of the
/// `only_deleted` scope `#[repository(..., soft_delete)]` emits — so "deleted"
/// is defined in exactly one place and this page can never drift from what the
/// index hides. Each row offers Restore (undo) and Purge (the only hard delete
/// in this application).
#[secured]
#[get("/{plural}/trash")]
pub async fn trash(
    {locale_param}page_req: PageRequest,
    repo: Pg{pascal_name}Repository,
    flash: Flash,
    csrf: Option<CsrfToken>,
    csrf_field: Option<CsrfFormField>,
) -> AutumnResult<Markup> {{
    let page_data: Page<{pascal_name}> = repo.page_only_deleted(&page_req).await?;
    // Purge is irreversible, so it goes through the framework's server-rendered
    // confirm dialog rather than an inline `window.confirm` handler: the default
    // CSP is `script-src 'self'` with no `'unsafe-inline'`, which blocks an
    // inline event attribute outright — the form would submit with no prompt at
    // all, which is worse than promising one. `confirm_action` renders a
    // `<dialog>` driven by the `autumn-widgets.js` the generated layout already
    // loads, plus a `<noscript>` fallback so the action stays reachable without
    // JavaScript.
    let purge_csrf = csrf.as_ref().map(|token| token.token()).unwrap_or_default();
{trash_label_binds}{trash_columns}    // The `{deleted_at_header}` stamp goes BEFORE the trailing "Show" link column that
    // `columns` ends with, so the data columns stay together and the two link
    // columns stay at the end of the row.
    columns.insert(
        columns.len() - 1,
        autumn_web::widgets::Column::new({deleted_at_header_expr}, |row: &{pascal_name}| maud::html! {{ (row.deleted_at.as_ref().map(ToString::to_string).unwrap_or_default()) }}),
    );
    columns.push(autumn_web::widgets::Column::new({actions_header_expr}, |row: &{pascal_name}| {{
        // Titled per row rather than once for the whole page: a page-sized
        // trash renders one dialog per row, and identical titles would put a
        // run of indistinguishable `<h2>`s in the heading outline — and leave
        // the person confirming an irreversible delete with nothing on screen
        // saying WHICH {snake_name} they are about to destroy.
        let purge_title = {purge_title_expr};
        {purge_cancel_bind}let purge_confirm = autumn_web::widgets::ConfirmActionConfig::new()
            .title(&purge_title){purge_cancel}
            .message(maud::html! {{ p {{ {purge_warning} }} }});
        let purge_confirm = match csrf_field.as_ref() {{
            Some(field) => purge_confirm.csrf_field(field.0.as_str()),
            None => purge_confirm,
        }};
        maud::html! {{
            form action=(paths::restore({route_key_display_expr})) method="post" {{
                (csrf_input(csrf.as_ref(), csrf_field.as_ref()))
                (autumn_web::a11y::Button::new({restore_button}).submit())
            }}
            (autumn_web::widgets::confirm_action(
                &format!("purge-{{}}", row.id),
                {purge_button},
                &paths::purge({route_key_display_expr}),
                autumn_web::reexports::http::Method::POST,
                purge_csrf,
                &purge_confirm,
            ))
        }}
    }}));
    Ok({layout_fn}({trash_title}, {cp_trash}{flash_arg}, html! {{
        h1 {{ {trash_heading} }}
        (autumn_web::a11y::Link::new(paths::index(), {back_to_list}))
        (autumn_web::widgets::data_table(&page_data.content, &columns, &autumn_web::widgets::DataTableConfig::new({trash_empty}).base_path(&paths::trash())))
        (pagination_nav(&page_data, &PagerOptions::new(&paths::trash()){pager_labels}))
    }}))
}}

/// `POST /{plural}/{{{id_url_segment}}}/restore` — put a trashed {snake_name} back.
///
/// Clears `deleted_at` through the repository's generated `restore`, so the row
/// reappears in the index (which filters `deleted_at IS NULL`) and drops out of
/// the trash. 404s for a {snake_name} that is not in the trash.
#[secured]
#[post("/{plural}/{{{id_url_segment}}}/restore")]
pub async fn restore(
    {locale_param}{id_param_decl},
    mut db: {db_ty},
    repo: Pg{pascal_name}Repository,
    flash: Flash,{trash_authz_params}
) -> AutumnResult<autumn_web::Redirect> {{
{trash_guard_load}{trash_authz_call}    drop(db);
    repo.restore(row.id).await?;
    // The redirect lands back on the Trash page (the row is gone from it), so
    // the flash has to say where the {snake_name} actually went.
    flash.success({flash_restored}).await;
    Ok(autumn_web::Redirect::to(&paths::trash()))
}}

/// `POST /{plural}/{{{id_url_segment}}}/purge` — permanently delete a trashed {snake_name}.
///
/// The ONLY hard delete in this application: every other path marks
/// `deleted_at`. Routed through the repository's generated `purge`, and reached
/// only for a row that was in the trash when this request loaded it — so a
/// {snake_name} cannot be destroyed here without having been soft-deleted first.
///
/// SECURITY: this is irreversible and is authorized by exactly the same
/// `"delete"` policy check as the recoverable `destroy`. If permanent deletion
/// should be a higher bar in your app — admins only, or a re-authentication
/// step — tighten it in `{pascal_name}Policy` or add `#[reauthenticate]` here;
/// the generated policy authorizes any authenticated user by default.
///
/// The trash-membership check and the delete run on separate connections (the
/// repository takes its own), so a `restore` that commits in between means this
/// hard-deletes a row that just became live again. Nobody can reach the delete
/// without the row having been trashed, but if losing that race is unacceptable,
/// replace the `purge` call with a filtered `diesel::delete(… .filter(
/// {plural}::deleted_at.is_not_null()))` on this handler's own connection.
#[secured]
#[post("/{plural}/{{{id_url_segment}}}/purge")]
pub async fn purge(
    {locale_param}{id_param_decl},
    mut db: {db_ty},
    repo: Pg{pascal_name}Repository,
    flash: Flash,{trash_authz_params}
) -> AutumnResult<autumn_web::Redirect> {{
{trash_guard_load}{trash_authz_call}    drop(db);
    repo.purge(row.id).await?;
    flash.success({flash_purged}).await;
    Ok(autumn_web::Redirect::to(&paths::trash()))
}}
"#
        )
    } else {
        String::new()
    };

    // The position field's `move_up`/`move_down` handlers (#1358). Moving a row is an edit, so
    // they authorize with the "edit" action, as `edit_form` and `update` do.
    let reorder_section = if reorder_enabled {
        format!(
            r#"
/// `POST /{plural}/{{{id_url_segment}}}/move_up` — move a {snake_name} one position toward the start of its list.
#[secured]
#[post("/{plural}/{{{id_url_segment}}}/move_up")]
pub async fn move_up(
    {locale_param}{id_param_decl},
    mut db: {db_ty},
    repo: Pg{pascal_name}Repository,
    flash: Flash,{edit_destroy_authz_params}
) -> AutumnResult<autumn_web::Redirect> {{
    let row: {pascal_name} = {plural}::table
        .{find_expr}
        .select({pascal_name}::as_select())
        .first(&mut *db)
        .await
        .map_err(AutumnError::not_found)?;
    {authz_edit_call}drop(db);
    repo.move_up(row.id).await?;
    flash.success({flash_moved}).await;
    Ok(autumn_web::Redirect::to(&paths::index()))
}}

/// `POST /{plural}/{{{id_url_segment}}}/move_down` — move a {snake_name} one position toward the end of its list.
#[secured]
#[post("/{plural}/{{{id_url_segment}}}/move_down")]
pub async fn move_down(
    {locale_param}{id_param_decl},
    mut db: {db_ty},
    repo: Pg{pascal_name}Repository,
    flash: Flash,{edit_destroy_authz_params}
) -> AutumnResult<autumn_web::Redirect> {{
    let row: {pascal_name} = {plural}::table
        .{find_expr}
        .select({pascal_name}::as_select())
        .first(&mut *db)
        .await
        .map_err(AutumnError::not_found)?;
    {authz_edit_call}drop(db);
    repo.move_down(row.id).await?;
    flash.success({flash_moved}).await;
    Ok(autumn_web::Redirect::to(&paths::index()))
}}
"#
        )
    } else {
        String::new()
    };

    // Non-live indexes, sharded included, render a `data_table` that labels `references`
    // columns from a per-view label map (#1146). The `--live` `<ul>` shows raw ids.
    //
    // Sort and filter (#1126) are off for `--live`: its `<ul>` has no headers for sort links,
    // and the SSE swap owns the list DOM. `--live-validation` alone gets the normal table.
    let columns_let = if live {
        String::new()
    } else {
        render_columns_vec(
            backend,
            pascal_name,
            snake_name,
            fields,
            &reference_displays,
            false,
            route_key_field,
            true,
            labels,
        )
    };
    let index_label_loads = if live {
        String::new()
    } else {
        render_index_reference_label_loads(&display_reference_fields, &reference_displays)
    };
    // The plain index takes `mut db: Db` only when it has labels to load. The sharded index
    // always takes a `ShardedDb` for `from_shard`, made `mut` when it also runs the loader.
    let index_db_param = if index_label_loads.is_empty() {
        ""
    } else {
        "mut db: Db,\n    "
    };
    let sharded_index_db = if index_label_loads.is_empty() {
        "db: ShardedDb"
    } else {
        "mut db: ShardedDb"
    };
    let index_columns_labeled = if index_label_loads.is_empty() {
        columns_let
    } else {
        render_columns_vec(
            backend,
            pascal_name,
            snake_name,
            fields,
            &reference_displays,
            true,
            route_key_field,
            true,
            labels,
        )
    };
    // The index and the search fragment share this prelude, so a searched list keeps its row
    // checkboxes (#1312). `bulk_cfg` is bound before `columns`, whose cell closure borrows it,
    // so `columns` drops first.
    let index_columns_labeled = if bulk_delete_enabled {
        let with_mut =
            index_columns_labeled.replacen("    let columns:", "    let mut columns:", 1);
        format!(
            "    let bulk_action = paths::bulk_delete();\n    \
             {bulk_label_binds}let bulk_cfg = autumn_web::widgets::BulkActionsConfig::new(&bulk_action){bulk_labels};\n\
             {with_mut}    \
             columns.insert(0, autumn_web::widgets::Column::new(\"\", |row: &{pascal_name}| maud::html! {{ (autumn_web::widgets::bulk_select_checkbox(row.id, &bulk_cfg)) }}));\n"
        )
    } else {
        index_columns_labeled
    };
    // The no-JS Move up / Move down forms (#1358). Pushed at the end, after any bulk checkbox
    // column, so the two features compose.
    let index_columns_labeled = if reorder_enabled {
        let with_mut =
            index_columns_labeled.replacen("    let columns:", "    let mut columns:", 1);
        format!(
            "{with_mut}    \
             columns.push(autumn_web::widgets::Column::new(\"\", |row: &{pascal_name}| maud::html! {{\n\
             form action=(paths::move_up({route_key_display_expr})) method=\"post\" {{\n\
             (csrf_input(csrf.as_ref(), csrf_field.as_ref()))\n\
             (submit_token_input(submit_token.as_ref(), submit_field.as_ref()))\n\
             (autumn_web::a11y::Button::new({move_up_button}).submit())\n\
             }}\n\
             form action=(paths::move_down({route_key_display_expr})) method=\"post\" {{\n\
             (csrf_input(csrf.as_ref(), csrf_field.as_ref()))\n\
             (submit_token_input(submit_token.as_ref(), submit_field.as_ref()))\n\
             (autumn_web::a11y::Button::new({move_down_button}).submit())\n\
             }}\n\
             }}));\n"
        )
    } else {
        index_columns_labeled
    };
    // The CSRF and submit-token extractors for the bulk-delete (#1312) and Move up/down
    // (#1358) forms. `SubmitTokenLayer` waves a tokenless request through, so without the
    // token a double-click would run a destructive or reordering action twice (#1360). Both
    // forms render all four inputs, so every emitted param is used.
    //
    // Under `--i18n` the four collapse into one tuple parameter (#1349): axum's `Handler`
    // impls stop at 16 arguments, and `locale: Locale` would push the owner-scoped `search`
    // handler (13 declared, 3 injected by `#[secured]`/`#[get]`) to 17.
    let bulk_csrf_params = if !bulk_delete_enabled && !reorder_enabled {
        String::new()
    } else if labels.enabled() {
        "\n    (csrf, csrf_field, submit_token, submit_field): (Option<CsrfToken>, \
         Option<CsrfFormField>, Option<SubmitToken>, Option<SubmitFormField>),"
            .to_owned()
    } else {
        "\n    csrf: Option<CsrfToken>,\n    csrf_field: Option<CsrfFormField>,\n    \
         submit_token: Option<SubmitToken>,\n    submit_field: Option<SubmitFormField>,"
            .to_owned()
    };
    // The `Option<&str>` values `bulk_actions_form` takes for its hidden CSRF and
    // submit-token inputs.
    let bulk_csrf_args = "csrf.as_ref().map(|t| t.token()), csrf_field.as_ref().map(|f| f.0.as_str()), \
         submit_token.as_ref().map(|t| t.token()), submit_field.as_ref().map(|f| f.0.as_str())";
    // The table config matches what `repo.list(&list_query, ..)` applies (#1126): `.query(..)`
    // keeps the filters on sort links, and `.active_sort`/`.active_dir` mark the sort column.
    let table_render = if live {
        String::new()
    } else if owner_scoped_index && !owner_scoped_standard {
        // The owner-scoped `--sharded`/`--live-validation` index (#1830) runs a manual
        // owner-filtered query and extracts no `ListQuery`, so it has no sort/filter.
        format!(
            r"(autumn_web::widgets::data_table(&page_data.content, &columns, &autumn_web::widgets::DataTableConfig::new({index_empty}).base_path(&paths::index())))"
        )
    } else {
        format!(
            r"(autumn_web::widgets::data_table(&page_data.content, &columns, &autumn_web::widgets::DataTableConfig::new({index_empty}).base_path(&paths::index()).query(raw_query.as_deref().unwrap_or_default()).active_sort(list_query.sort().unwrap_or_default()).active_dir(list_query.direction())))"
        )
    };

    let list_render = if live { &live_ul_render } else { &table_render };
    // The non-live pager keeps the active sort and filter on its links via
    // `PagerOptions::query` (#1126). The `--live` variants extract no `RawQuery`.
    let pager_line = if live {
        format!("(pagination_nav(&page_data, &PagerOptions::new(&paths::index()){pager_labels}))")
    } else {
        format!(
            "(pagination_nav(&page_data, &PagerOptions::new(&paths::index()).query(pager_query){pager_labels}))"
        )
    };
    // The index's "Export CSV" link (#1315). Its href carries the index's query string, so the
    // export matches the sorted, filtered rows on screen. It stays outside the bulk-actions
    // `<form>`: an export is not a selection action.
    //
    // Without `--searchable` it is page furniture next to "New …". With it, the link goes
    // inside the `#{plural}-search-results` container: the search swaps results without
    // pushing a URL, so a link outside would survive the swap and export the unsearched rows.
    // Inside, the swap replaces it, and searched results offer no export.
    let (export_href_let, export_link) = if export_enabled {
        (
            "    let export_href = if pager_query.is_empty() {\n        \
             paths::export_csv()\n    \
             } else {\n        \
             format!(\"{}?{}\", paths::export_csv(), pager_query)\n    \
             };\n",
            // The explicit `" "` matters: Maud drops whitespace between nodes, so the anchors
            // would render as one run ("New PostExport CSV").
            format!(
                "\n        \" \"\n        \
                 (autumn_web::a11y::Link::new(export_href, {export_csv_text}))"
            ),
        )
    } else {
        ("", String::new())
    };
    // Without a search box the link is furniture; otherwise `index_list_block` places it in
    // the results container. The two copies differ only in indentation (8 vs 12 spaces).
    let export_link_furniture = if search_enabled {
        ""
    } else {
        export_link.as_str()
    };
    // The "Import CSV" (#1393) and "Trash" (#1332) links describe no row set, so a search swap
    // cannot make them stale: they stay page furniture even on a searchable scaffold.
    let import_link_furniture = if import_enabled {
        format!(
            "\n        \" \"\n        \
             (autumn_web::a11y::Link::new(paths::import_form(), {}))",
            labels.lit("common.import.csv", "Import CSV")
        )
    } else {
        String::new()
    };
    let trash_link_furniture = if trash_enabled {
        format!(
            "\n        \" \"\n        \
             (autumn_web::a11y::Link::new(paths::trash(), {}))",
            labels.lit("common.trash", "Trash")
        )
    } else {
        String::new()
    };
    let export_link_in_results = if search_enabled {
        format!(
            "\n            \" \"\n            \
             (autumn_web::a11y::Link::new(export_href, {export_csv_text}))"
        )
    } else {
        String::new()
    };
    // The list and pager sit inside the bulk-actions `<form>` (#1312), so each checkbox
    // submits with the delete button. The "New …" link, htmx script and search box stay out.
    //
    // When searchable, the form goes inside the `#{plural}-search-results` container, not
    // around it: the `/search` fragment is itself a whole form, and the parser drops a form
    // nested in a form. The container is seeded server-side, so the first paint needs no extra
    // request and works without JavaScript. The search box is the input-only
    // `active_search_input`: `active_search` would render a second container with the same id.
    // The shared layout does not load htmx, so its `<script>` is inlined.
    let index_list_block = if search_enabled {
        // The export link goes inside the swapped container but outside the bulk form.
        let inner = if bulk_delete_enabled {
            format!(
                "div id=\"{plural}-search-results\" {{\n            \
                 (autumn_web::widgets::bulk_actions_form(&bulk_cfg, {bulk_csrf_args}, html! {{\n                \
                 {list_render}\n                {pager_line}\n            }})){export_link_in_results}\n        }}"
            )
        } else {
            format!(
                "div id=\"{plural}-search-results\" {{\n            {list_render}\n            {pager_line}{export_link_in_results}\n        }}"
            )
        };
        format!(
            "script src=(autumn_web::htmx::HTMX_JS_PATH) {{}}\n        \
             (autumn_web::widgets::active_search_input(\"{snake_name}-search\", {search_box_label}, \
             &autumn_web::widgets::ActiveSearchConfig::new(\"/{plural}/search\", \"#{plural}-search-results\")\
             .placeholder({search_box_placeholder})))\n        \
             {inner}"
        )
    } else if bulk_delete_enabled {
        format!(
            "(autumn_web::widgets::bulk_actions_form(&bulk_cfg, {bulk_csrf_args}, html! {{\n            {list_render}\n            {pager_line}\n        }}))"
        )
    } else {
        format!("{list_render}\n        {pager_line}")
    };
    let show_rows = render_show_property_rows(all_fields, &reference_displays, labels);
    let show_prop_binds = render_show_property_label_binds(all_fields, snake_name, labels);
    let show_label_loads = render_show_reference_label_loads(all_fields, &reference_displays);

    // The owner-scoped index's manual query runs on a `ShardedDb` pinned to the current shard
    // when `--sharded` (#1830).
    let owner_index_db_param = if sharded {
        "mut db: ShardedDb"
    } else {
        "mut db: Db"
    };
    let index_handler = if owner_scoped_standard {
        // Standard owner-scoped index (#1841). Security invariant: this branch calls only
        // `list_scoped(owner_id, ..)`, never the unscoped `repo.list`/`repo.page`, so sort,
        // filter and search stay scoped to the current user.
        format!(
            r#"/// `GET /{plural}` — paginated, sortable, filterable list of the {snake_name}s
/// the current user owns.
///
/// Accepts `?page=N&size=M` paging plus allowlisted `?sort=col&dir=asc|desc`
/// and `?filter[col]=val` params (the [`ListQuery`] extractor). Unknown or
/// malicious sort/filter keys are ignored against the model's column allowlist,
/// so this never 400s and can never inject SQL. Filtered to the authenticated
/// user's rows (owner column `{owner_col}`) via the repository's owner-scoped
/// `list_scoped` — the same rule the registered `{pascal_name}Scope` enforces
/// for `#[repository(scope = ...)]` index routes. This handler never calls the
/// unscoped `list`/`page`, so it cannot return another user's rows.
#[secured]
#[get("/{plural}")]
#[allow(clippy::too_many_arguments)]
pub async fn index(
    {locale_param}list_query: ListQuery,
    RawQuery(raw_query): RawQuery,
    page_req: PageRequest,
    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,
    session: autumn_web::session::Session,
    repo: Pg{pascal_name}Repository,
    {index_db_param}flash: Flash,{bulk_csrf_params}
) -> AutumnResult<Markup> {{
    let ctx = autumn_web::authorization::PolicyContext::from_request(&state, &session).await;
    let owner_id = ctx.user_id_i64().unwrap_or(-1);
    let page_data: Page<{pascal_name}> = repo.list_scoped(owner_id, &list_query, &page_req).await?;
    let pager_query = raw_query.as_deref().unwrap_or("");
{export_href_let}{index_label_loads}{index_columns_labeled}{resource_bind}    Ok({layout_fn}({index_title}, {cp_index}{flash_arg}, html! {{
        h1 {{ {index_heading} }}
        a href=(paths::new()) {{ {new_link_markup} }}{export_link_furniture}{import_link_furniture}
        {index_list_block}
    }}))
}}"#
        )
    } else if owner_scoped_index {
        // Owner-scoped index for `--sharded`/`--live`/`--live-validation` (#1125, #1830):
        // their repositories have no `owner =` attr, so there is no scoped method. A
        // filtered `COUNT(*)` + `LIMIT/OFFSET` query feeds `Page::new`. Only the initial
        // server-rendered list is owner-scoped; the `--live` SSE broadcast is unchanged.
        format!(
            r#"/// `GET /{plural}` — paginated list of {snake_name}s the current user owns.
///
/// Accepts `?page=N&size=M` query parameters via the [`PageRequest`] extractor.
/// Out-of-range or missing values are clamped silently — list endpoints never
/// return HTTP 400 for bad paging parameters. Filtered to the authenticated
/// user's rows (owner column `{owner_col}`) — the same rule the registered
/// `{pascal_name}Scope` enforces for `#[repository(scope = ...)]` index routes.
#[secured]
#[get("/{plural}")]
#[allow(clippy::too_many_arguments)]
pub async fn index(
    {locale_param}page_req: PageRequest,
    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,
    session: autumn_web::session::Session,
    {owner_index_db_param},
    flash: Flash,
) -> AutumnResult<Markup> {{
    let ctx = autumn_web::authorization::PolicyContext::from_request(&state, &session).await;
    let owner_id = ctx.user_id_i64().unwrap_or(-1);
    let total: i64 = {plural}::table
        .filter({plural}::{owner_col}.eq(owner_id))
        .count()
        .get_result(&mut *db)
        .await?;
    let items: Vec<{pascal_name}> = {plural}::table
        .filter({plural}::{owner_col}.eq(owner_id))
        .select({pascal_name}::as_select())
        .limit(page_req.limit())
        .offset(page_req.offset())
        .load(&mut *db)
        .await?;
    let page_data: Page<{pascal_name}> = Page::new(items, total, &page_req);
{index_label_loads}{index_columns_labeled}{resource_bind}    Ok({layout_fn}({index_title}, {cp_index}{flash_arg}, html! {{
        h1 {{ {index_heading} }}
        (autumn_web::a11y::Link::new("/{plural}/new", {new_link_text}))
        {list_render}
        (pagination_nav(&page_data, &PagerOptions::new("/{plural}"){pager_labels}))
    }}))
}}"#
        )
    } else if sharded {
        if live {
            format!(
                r#"/// `GET /{plural}` — paginated list of {snake_name}s.
///
/// Accepts `?page=N&size=M` query parameters via the [`PageRequest`] extractor.
/// Out-of-range or missing values are clamped silently — list endpoints never
/// return HTTP 400 for bad paging parameters.
#[get("/{plural}")]
#[allow(clippy::too_many_arguments)]
pub async fn index(
    {locale_param}page_req: PageRequest,
    db: ShardedDb,
    flash: Flash,
) -> AutumnResult<Markup> {{
    let repo = Pg{pascal_name}Repository::from_shard(&db);
    let page_data: Page<{pascal_name}> = repo.page(&page_req).await?;
{resource_bind}    Ok({layout_fn}({index_title}, {cp_index}{flash_arg}, html! {{
        h1 {{ {index_heading} }}
        (autumn_web::a11y::Link::new(paths::new(), {new_link_text}))
        {index_list_block}
    }}))
}}"#
            )
        } else {
            format!(
                r#"/// `GET /{plural}` — paginated, sortable, filterable list of {snake_name}s.
///
/// Accepts `?page=N&size=M` paging plus allowlisted `?sort=col&dir=asc|desc`
/// and `?filter[col]=val` params (the [`ListQuery`] extractor). Unknown or
/// malicious sort/filter keys are ignored against the model's column allowlist,
/// so this never 400s and can never inject SQL. `from_shard` keeps the query
/// pinned to a single shard.
#[get("/{plural}")]
#[allow(clippy::too_many_arguments)]
pub async fn index(
    {locale_param}list_query: ListQuery,
    RawQuery(raw_query): RawQuery,
    page_req: PageRequest,
    {sharded_index_db},
    flash: Flash,
) -> AutumnResult<Markup> {{
    let repo = Pg{pascal_name}Repository::from_shard(&db);
    let page_data: Page<{pascal_name}> = repo.list(&list_query, &page_req).await?;
    let pager_query = raw_query.as_deref().unwrap_or("");
{index_label_loads}{index_columns_labeled}{resource_bind}    Ok({layout_fn}({index_title}, {cp_index}{flash_arg}, html! {{
        h1 {{ {index_heading} }}
        (autumn_web::a11y::Link::new(paths::new(), {new_link_text}))
        {index_list_block}
    }}))
}}"#
            )
        }
    } else if live {
        format!(
            r#"/// `GET /{plural}` — paginated list of {snake_name}s.
///
/// Accepts `?page=N&size=M` query parameters via the [`PageRequest`] extractor.
/// Out-of-range or missing values are clamped silently — list endpoints never
/// return HTTP 400 for bad paging parameters.
#[get("/{plural}")]
#[allow(clippy::too_many_arguments)]
pub async fn index(
    {locale_param}page_req: PageRequest,
    repo: Pg{pascal_name}Repository,
    flash: Flash,
) -> AutumnResult<Markup> {{
    let page_data: Page<{pascal_name}> = repo.page(&page_req).await?;
{resource_bind}    Ok({layout_fn}({index_title}, {cp_index}{flash_arg}, html! {{
        h1 {{ {index_heading} }}
        (autumn_web::a11y::Link::new(paths::new(), {new_link_text}))
        {index_list_block}
    }}))
}}"#
        )
    } else {
        format!(
            r#"/// `GET /{plural}` — paginated, sortable, filterable list of {snake_name}s.
///
/// Accepts `?page=N&size=M` paging plus allowlisted `?sort=col&dir=asc|desc`
/// and `?filter[col]=val` params (the [`ListQuery`] extractor). Unknown or
/// malicious sort/filter keys are ignored against the model's column allowlist,
/// so this never 400s and can never inject SQL.
#[get("/{plural}")]
#[allow(clippy::too_many_arguments)]
pub async fn index(
    {locale_param}list_query: ListQuery,
    RawQuery(raw_query): RawQuery,
    page_req: PageRequest,
    repo: Pg{pascal_name}Repository,
    {index_db_param}flash: Flash,{bulk_csrf_params}
) -> AutumnResult<Markup> {{
{default_sort_let}    let page_data: Page<{pascal_name}> = repo.list(&list_query, &page_req).await?;
    let pager_query = raw_query.as_deref().unwrap_or("");
{export_href_let}{index_label_loads}{index_columns_labeled}{resource_bind}    Ok({layout_fn}({index_title}, {cp_index}{flash_arg}, html! {{
        h1 {{ {index_heading} }}
        (autumn_web::a11y::Link::new(paths::new(), {new_link_text})){export_link_furniture}{import_link_furniture}{trash_link_furniture}
        {index_list_block}
    }}))
}}"#
        )
    };

    // `ListQuery` and `RawQuery` are extracted only by the non-live index handlers; the
    // `--live` index would leave these imports unused (#1126).
    let sort_imports = if live {
        String::new()
    } else {
        "use autumn_web::pagination::ListQuery;\n\
         use autumn_web::reexports::axum::extract::RawQuery;\n"
            .to_owned()
    };

    // The stream handler uses the fully-qualified axum path, so no `IntoResponse` import.
    let db_import = if sharded {
        "use autumn_web::flash::{Flash, flash_messages};\n\
         use autumn_web::form::{Changeset, IntoChangeset};\n\
         use autumn_web::sharding::ShardedDb;\n\
         use autumn_web::{AutumnError, AutumnResult, Markup, get, html, post, secured};"
            .to_owned()
    } else {
        "use autumn_web::flash::{Flash, flash_messages};\n\
         use autumn_web::form::{Changeset, IntoChangeset};\n\
         use autumn_web::{AutumnError, AutumnResult, Db, Markup, get, html, post, secured};"
            .to_owned()
    };

    // The resource's table plus each referenced table, for the form selects and the index/show
    // label loads (#1146), hence the display-scoped set: `--live-validation` skips the selects
    // but keeps the label loads. Missing targets are already excluded:
    // importing a table with no `diesel::table!` entry would not compile.
    let schema_import = {
        let mut extra_tables: BTreeSet<String> = display_reference_fields
            .iter()
            .filter_map(|f| f.reference_table())
            .collect();
        extra_tables.remove(plural);
        if extra_tables.is_empty() {
            plural.to_owned()
        } else {
            let mut list = plural.to_owned();
            for table in extra_tables {
                let _ = write!(list, ", {table}");
            }
            format!("{{{list}}}")
        }
    };

    // One inline-validation handler per validated field. Each decodes the whole form (htmx's
    // `hx-include="closest form"` posts every field) with `create`'s `decode_form`, so the
    // `#[validate(...)]` rules live in one place, and returns the field's full wrapper: the
    // swap is `outerHTML`, so a bare `<span>` would delete the input. Rich-text columns are
    // excluded (#1255); this filter must match `validated_field_names` in `plan_scaffold`, or
    // the mounted routes and the emitted handlers drift apart.
    let htmx_validated: Vec<(&String, &Vec<String>)> = validations
        .iter()
        .filter(|(name, _)| {
            !fields.iter().any(|f| {
                // A phone or color control has no htmx path (#3405).
                &&f.name == name && (f.kind.is_rich_text() || f.constraints.widget.is_some())
            })
        })
        .collect();
    let validate_handlers = if live_validation {
        let mut vh = String::new();
        for (field_name, rules) in &htmx_validated {
            let rule_comment = rules.join(", ");
            let label = humanize_label(field_name);
            let field = fields.iter().find(|f| f.name == **field_name);
            // A constrained `String`/`Text` field renders as a raw-markup control with HTML5
            // attributes (`minlength`, `maxlength`, `type="email"`), so its fragment must return
            // the same markup, or the `outerHTML` swap would drop those guards (#1750).
            let constrained = field.and_then(|f| {
                html5_constraint_spec(f).and_then(|(input_type, _attrs)| {
                    // Numerics have no htmx wrapper to swap, so only text controls qualify.
                    matches!(f.kind, FieldKind::String | FieldKind::Text).then_some((f, input_type))
                })
            });
            let _ = write!(
                vh,
                "\n\n/// `POST /{plural}/validate/{field_name}` — inline validation fragment.\n"
            );
            let _ = writeln!(
                vh,
                "///\n/// Decodes the full submitted form, validates it against the `{rule_comment}`\n\
                 /// rule declared on `{pascal_name}Form`, and returns the `{field_name}` field's\n\
                 /// wrapper (input + inline error) for htmx's `hx-swap=\"outerHTML\"` on\n\
                 /// `hx-trigger=\"change\"` to swap in place."
            );
            let _ = writeln!(vh, "#[post(\"/{plural}/validate/{field_name}\")]");
            let _ = writeln!(
                vh,
                "pub async fn validate_{field_name}(body: autumn_web::reexports::axum::body::Bytes) -> autumn_web::Markup {{"
            );
            vh.push_str("    let Ok(form) = decode_form(body) else {\n");
            vh.push_str("        return autumn_web::html! {};\n");
            vh.push_str("    };\n");
            vh.push_str("    let changeset = form.into_changeset();\n");
            if let Some((f, input_type)) = constrained {
                let url = format!("paths::validate_{field_name}()");
                let markup = render_live_constrained_field(f, "changeset", input_type, Some(&url));
                let _ = writeln!(vh, "    autumn_web::html! {{\n        {markup}\n    }}");
            } else {
                // Match `render_changeset_form_inputs`: a non-nullable field must keep
                // `required`/`aria-required` after the wrapper is swapped in.
                let helper = if field.is_some_and(|f| f.nullable) {
                    "text_input_htmx"
                } else {
                    "required_text_input_htmx"
                };
                let _ = writeln!(
                    vh,
                    "    autumn_web::form::{helper}(&changeset, \"{field_name}\", \"{label}\", &paths::validate_{field_name}())"
                );
            }
            vh.push_str("}\n");
        }
        vh
    } else {
        String::new()
    };

    // One `POST /{plural}/preview/{field}` endpoint per `richtext` column (#1255). It renders
    // through the sanitizing `markdown::render_user_content`, as the show view does, so the
    // preview matches what a reader will see.
    let preview_handlers = {
        let mut ph = String::new();
        for f in rich_text_fields(fields) {
            let field_name = &f.name;
            let _ = write!(
                ph,
                "\n\n/// `POST /{plural}/preview/{field_name}` — sanitized Markdown preview fragment.\n"
            );
            let _ = writeln!(
                ph,
                "///\n/// Decodes the submitted form and returns `{field_name}` rendered through\n\
                 /// `autumn_web::markdown::render_user_content`, which disables raw-HTML\n\
                 /// passthrough and runs the output through an allowlist sanitizer. htmx swaps\n\
                 /// the fragment into `#{field_name}-preview` (`hx-swap=\"innerHTML\"`), so the\n\
                 /// author previews exactly the markup a reader will get."
            );
            let _ = writeln!(ph, "#[post(\"/{plural}/preview/{field_name}\")]");
            let _ = writeln!(
                ph,
                "pub async fn preview_{field_name}(body: autumn_web::reexports::axum::body::Bytes) -> autumn_web::Markup {{"
            );
            // Read only the previewed field, never `decode_form`: on a fresh `new` page the
            // other columns arrive blank, and decoding the form struct would fail on the first
            // empty typed field (`count=` into an `i64`), blanking the preview.
            let _ = writeln!(
                ph,
                "    let source = autumn_web::form::field_from_urlencoded(&body, \"{field_name}\")\n        .unwrap_or_default();"
            );
            let _ = writeln!(ph, "    autumn_web::markdown::render_user_content(&source)");
            ph.push_str("}\n");
        }
        ph
    };

    // `autumn_web::paths![…]` emits `pub mod paths`, re-exporting each handler's typed path
    // helper (#1133). Every href, form action and redirect calls into it, so the route-macro
    // paths are the single source of truth. `new_form`/`edit_form`/`destroy` carry
    // `name = "new"|"edit"|"delete"` overrides, hence these names.
    let paths_macro = {
        let mut names: Vec<String> = vec![
            "index".to_owned(),
            "show".to_owned(),
            "new".to_owned(),
            "create".to_owned(),
            "edit".to_owned(),
            "update".to_owned(),
            "delete".to_owned(),
        ];
        // Each optional helper is gated with its handler.
        if bulk_delete_enabled {
            names.push("bulk_delete".to_owned());
        }
        if export_enabled {
            names.push("export_csv".to_owned());
        }
        // One URL, two helpers: GET `import_form` and POST `import`, like `index` and `create`,
        // so a call site shows which verb it means (#1393).
        if import_enabled {
            names.push("import_form".to_owned());
            names.push("import".to_owned());
        }
        if trash_enabled {
            names.push("trash".to_owned());
            names.push("restore".to_owned());
            names.push("purge".to_owned());
        }
        if reorder_enabled {
            names.push("move_up".to_owned());
            names.push("move_down".to_owned());
        }
        if live {
            names.push("events".to_owned());
        }
        if nesting.is_some() {
            names.push("nested_index".to_owned());
            names.push("nested_create".to_owned());
        }
        if live_validation {
            for (field_name, _) in &htmx_validated {
                names.push(format!("validate_{field_name}"));
            }
        }
        for f in rich_text_fields(fields) {
            names.push(format!("preview_{}", f.name));
        }
        for f in &sm_fields {
            let field = &f.name;
            names.push(format!("transition_{field}"));
        }
        let mut out = String::from("\n\nautumn_web::paths![\n");
        for name in &names {
            let _ = writeln!(out, "    {name},");
        }
        out.push_str("];\n");
        out
    };

    // The full-text search handler behind the index search box (#1319). An htmx request gets
    // the results fragment; a plain navigation (bookmark, shared pager link) gets the full
    // page, so search works without JavaScript. An empty `q` falls back to `page(&page_req)`.
    // The pager keeps the raw query string via `PagerOptions::query`, so `q` survives paging.
    //
    // The swapped fragment is the whole bulk form, not just the table: otherwise a search
    // would leave the checkboxes with no `<form>` or submit button around them (#1312).
    let search_results_table = format!(
        r#"(autumn_web::widgets::data_table(&page_data.content, &columns, &autumn_web::widgets::DataTableConfig::new({search_empty}).base_path("/{plural}/search")))"#
    );
    let search_results_pager = format!(
        r#"(pagination_nav(&page_data, &PagerOptions::new("/{plural}/search").query(pager_query){pager_labels}))"#
    );
    let search_results_body = if bulk_delete_enabled {
        format!(
            "(autumn_web::widgets::bulk_actions_form(&bulk_cfg, {bulk_csrf_args}, html! {{\n            \
             {search_results_table}\n            {search_results_pager}\n        }}))"
        )
    } else {
        format!("{search_results_table}\n        {search_results_pager}")
    };
    // The `--belongs-to` nested surface (#1323): the `children_section` the parent's `show`
    // renders, its standalone page, and the two nested handlers.
    let nested_section = nesting.map_or_else(String::new, |n| {
        render_nested_section(
            backend,
            pascal_name,
            snake_name,
            plural,
            n,
            fields,
            &reference_fields,
            &reference_displays,
            route_key_field,
            soft_delete,
            has_state_machine,
            lock_version.is_some(),
            !unique_fields.is_empty(),
            authorize,
            if owner_scoped_index { owner } else { None },
            layout_fn,
            &cp(&format!("/{}", n.parent_plural)),
            flash_arg,
        )
    });

    let search_handler = if search_enabled && owner_scoped_standard {
        // Owner-scoped search for the standard Db path (#1841). Security invariant: this branch
        // calls only `search_page_scoped`/`list_scoped` with `owner_id`, never the unscoped
        // `search_page`/`page`, so `/search` cannot surface another user's rows.
        let field_list = searchable.join(", ");
        format!(
            r#"

/// `GET /{plural}/search` — owner-scoped full-text search over {field_list}.
///
/// Powers the `active_search` box on the index list. Ranked by relevance via
/// the repository's owner-scoped `search_page_scoped`; an empty `q` falls back
/// to the owner-scoped `list_scoped` listing. htmx requests get only the
/// results fragment; non-htmx navigations (a bookmarked search URL, or a pager
/// link) get a full page so search still works without JavaScript. Every result
/// is filtered to the authenticated user (owner column `{owner_col}`); this
/// handler never calls the unscoped `search_page`/`page`.
#[derive(serde::Deserialize)]
pub struct {pascal_name}SearchQuery {{
    #[serde(default)]
    pub q: String,
}}

#[secured]
#[get("/{plural}/search")]
pub async fn search(
    {locale_param}autumn_web::extract::Query(query): autumn_web::extract::Query<{pascal_name}SearchQuery>,
    autumn_web::reexports::axum::extract::RawQuery(raw_query): autumn_web::reexports::axum::extract::RawQuery,
    list_query: ListQuery,
    page_req: PageRequest,
    hx: autumn_web::htmx::HxRequest,
    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,
    session: autumn_web::session::Session,
    repo: Pg{pascal_name}Repository,
    {index_db_param}flash: Flash,{bulk_csrf_params}
) -> AutumnResult<Markup> {{
    let ctx = autumn_web::authorization::PolicyContext::from_request(&state, &session).await;
    let owner_id = ctx.user_id_i64().unwrap_or(-1);
    let q = query.q.trim();
    // Preserve the request's raw query string (already percent-encoded) on pager
    // links so `q` survives pagination; `PagerOptions::query` strips the stale
    // `page`/`size` params and re-adds them per link.
    let pager_query = raw_query.as_deref().unwrap_or("");
    let page_data: Page<{pascal_name}> = if q.is_empty() {{
        repo.list_scoped(owner_id, &list_query, &page_req).await?
    }} else {{
        repo.search_page_scoped(owner_id, q, &page_req).await?
    }};
{index_label_loads}{index_columns_labeled}    let results = html! {{
        {search_results_body}
    }};
    if hx.is_htmx {{
        return Ok(results);
    }}
    Ok({layout_fn}({search_title}, {cp_index}{flash_arg}, html! {{
        h1 {{ {search_heading} }}
        a href="/{plural}" {{ {back_to_list_markup} }}
        div id="{plural}-search-results" {{ (results) }}
    }}))
}}"#
        )
    } else if search_enabled {
        let field_list = searchable.join(", ");
        let (repo_extractor, repo_bind) = if sharded {
            (
                format!("    {sharded_index_db},\n"),
                format!("    let repo = Pg{pascal_name}Repository::from_shard(&db);\n"),
            )
        } else {
            (
                format!("    repo: Pg{pascal_name}Repository,\n    {index_db_param}"),
                String::new(),
            )
        };
        format!(
            r#"

/// `GET /{plural}/search` — full-text search over {field_list}.
///
/// Powers the `active_search` box on the index list. Ranked by relevance via
/// the repository's `search_page`; an empty `q` falls back to the plain
/// `page(&page_req)` listing. htmx requests get only the results fragment;
/// non-htmx navigations (a bookmarked search URL, or a pager link) get a full
/// page so search still works without JavaScript.
#[derive(serde::Deserialize)]
pub struct {pascal_name}SearchQuery {{
    #[serde(default)]
    pub q: String,
}}

#[get("/{plural}/search")]
pub async fn search(
    {locale_param}autumn_web::extract::Query(query): autumn_web::extract::Query<{pascal_name}SearchQuery>,
    autumn_web::reexports::axum::extract::RawQuery(raw_query): autumn_web::reexports::axum::extract::RawQuery,
    page_req: PageRequest,
    hx: autumn_web::htmx::HxRequest,
{repo_extractor}    flash: Flash,{bulk_csrf_params}
) -> AutumnResult<Markup> {{
{repo_bind}    let q = query.q.trim();
    // Preserve the request's raw query string (already percent-encoded) on pager
    // links so `q` survives pagination; `PagerOptions::query` strips the stale
    // `page`/`size` params and re-adds them per link.
    let pager_query = raw_query.as_deref().unwrap_or("");
    let page_data: Page<{pascal_name}> = if q.is_empty() {{
        repo.page(&page_req).await?
    }} else {{
        repo.search_page(q, &page_req).await?
    }};
{index_label_loads}{index_columns_labeled}    let results = html! {{
        {search_results_body}
    }};
    if hx.is_htmx {{
        return Ok(results);
    }}
    Ok({layout_fn}({search_title}, {cp_index}{flash_arg}, html! {{
        h1 {{ {search_heading} }}
        (autumn_web::a11y::Link::new("/{plural}", {back_to_list}))
        div id="{plural}-search-results" {{ (results) }}
    }}))
}}"#
        )
    } else {
        String::new()
    };

    let file = format!(
        r"//! Generated by `autumn generate scaffold`.
//!
//! HTML route handlers for the resource. Edit freely — once generated,
//! these are ordinary user code.
{attachment_note}
use autumn_web::extract::Path;
{i18n_imports}use autumn_web::pagination::{{Page, PageRequest}};
{sort_imports}use autumn_web::reexports::axum::body::Bytes;
{serde_json_import}use autumn_web::security::{{CsrfFormField, CsrfToken, SubmitFormField, SubmitToken}};
use autumn_web::ui::pagination::{{PagerOptions, pagination_nav}};
{db_import}
use diesel::prelude::*;
use diesel_async::RunQueryDsl;

use crate::models::{snake_name}::{{{pascal_name}, New{pascal_name}{update_model_import}{enum_import_suffix}}};
use crate::repositories::{snake_name}::{{{pascal_name}Repository, Pg{pascal_name}Repository}};
use crate::schema::{schema_import};",
        attachment_note = if has_attachments {
            "//!\n\
             //! This scaffold includes file-attachment fields. Uploads work with ZERO\n\
             //! JavaScript: the generated `<form>` sets `enctype=\"multipart/form-data\"`,\n\
             //! and the `create`/`update` handlers accept an `autumn_web::extract::Multipart`\n\
             //! body, stream each file part straight to the configured blob store with\n\
             //! `MultipartField::save_to_blob_store`, and persist the resulting `Blob` on\n\
             //! the record. An edit that doesn't re-upload preserves the existing\n\
             //! attachment, and the show/edit views render the stored file through a\n\
             //! signed, time-bounded URL (`attachment_url`/`attachment_link` below).\n\
             //!\n\
             //! SIZE LIMITS: a file part larger than `security.upload.max_file_size_bytes`\n\
             //! (default 16 MiB) is rejected with 413, and a request larger than\n\
             //! `security.upload.max_request_size_bytes` (default 32 MiB) is rejected by\n\
             //! the global body cap. CSRF adds no ceiling of its own: the generated form\n\
             //! renders the CSRF and submit-token hidden inputs as its FIRST fields, so\n\
             //! the browser sends them well inside `security.csrf.token_scan_bytes`\n\
             //! however large the upload is — keep them first if you hand-edit the form.\n\
             //!\n\
             //! The `storage` + `multipart` features are enabled on `autumn-web`\n\
             //! automatically; configure `[storage]` in `autumn.toml` (local disk for dev,\n\
             //! S3 for prod).\n\
             //!\n\
             //! ADVANCED (opt-in): for very large files you can bypass the app process with\n\
             //! presigned direct-to-storage uploads — a CSRF-protected endpoint calls\n\
             //! `store.presign_put()`, the browser PUTs directly to storage, then\n\
             //! `autumn_web::storage::complete_direct_upload()` confirms the object (see the\n\
             //! `direct_upload_input` form helper and the `examples/reddit-clone` app). That\n\
             //! path requires JavaScript; the default multipart path above does not."
        } else {
            ""
        },
    ) + &{
        // Standard scaffolds use the app's shared `crate::layout` (#1130). Live views keep a
        // local `layout`: they need extra `<head>` scripts and a morph-enabled `<body>` the
        // shared shell cannot express.
        let private_layout = if shared_layout {
            String::new()
        } else {
            // `--live-validation` alone still needs htmx for its `hx-*` attributes.
            let live_head_scripts = if live {
                "\n                script src=(autumn_web::htmx::HTMX_JS_PATH) {};\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20script src=(autumn_web::htmx::HTMX_SSE_JS_PATH) {};\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20script src=(autumn_web::htmx::IDIOMORPH_JS_PATH) {};"
                    .to_owned()
            } else {
                "\n                script src=(autumn_web::htmx::HTMX_JS_PATH) {};\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20script src=(autumn_web::htmx::HTMX_SSE_JS_PATH) {};"
                    .to_owned()
            };
            let live_body_open = if live {
                r#"body hx-ext="morph""#
            } else {
                "body"
            };
            format!(
                r#"
/// Wrap content in a minimal HTML layout for the live view (needs extra
/// `<head>` scripts and a morph-enabled `<body>` the shared layout omits).
///
/// Pass `flash_messages(&flash.consume().await)` for the `flash` argument so
/// one-shot notices (set with `flash.success(...)` before a redirect) appear
/// on the next page.
fn layout(title: &str, flash: Markup, content: Markup) -> Markup {{
    html! {{
        (autumn_web::PreEscaped("<!DOCTYPE html>"))
        html lang="en" {{
            head {{
                meta charset="utf-8";
                title {{ (title) }}
                link rel="stylesheet" href=(autumn_web::flash::FLASH_CSS_PATH);{live_head_scripts}
            }}
            {live_body_open} {{
                (flash)
                (content)
            }}
        }}
    }}
}}
"#
            )
        };
        // The `show` section (#1326). Without a state machine it is the plain inline `show`
        // handler. With `:states(…)` fields it becomes a shared `show_view` helper (rendered
        // by `show` and each transition handler's 422 re-render), a `show` handler threading
        // CSRF for the transition forms, and one `POST /{plural}/{{id}}/transitions/{field}`
        // handler per state-machine field.
        //
        // With `--belongs-to`, the detail page links back to its parent (#1323).
        let show_parent_backlink = nesting.map_or_else(String::new, |n| {
            format!(
                "\n        \" \"\n        (autumn_web::a11y::Link::new(crate::routes::{}::paths::show(row.{}), \"Back to {}\"))",
                n.parent_plural, n.fk, n.parent_pascal
            )
        });
        // `--schema-org`: the JSON-LD block, after the property list. `show_view` borrows the
        // row; the plain `show` owns it.
        let (show_view_json_ld, show_json_ld) = if json_ld_fn.is_some() {
            ("        (json_ld(row))\n", "        (json_ld(&row))\n")
        } else {
            ("", "")
        };
        let json_ld_section = json_ld_fn.unwrap_or("");
        let show_section = if has_state_machine {
            // `show_view` only uses the DB to resolve reference display labels (#1146);
            // otherwise name it `_db` (no `mut`) to keep the generated crate warning-free.
            let show_view_db_param = if show_label_loads.trim().is_empty() {
                format!("_db: {db_ty}")
            } else {
                format!("mut db: {db_ty}")
            };
            let show_transition_label_binds =
                render_show_transition_label_binds(&sm_fields, snake_name, labels);
            // The group label and button text come from autumn-web (#2227). Under `--i18n` the
            // `_with_labels` variant takes them from the bundle; the bindings sit above the
            // `html!` block (see `render_show_transition_label_binds`) because
            // `TransitionLabels` borrows them.
            let mut show_transition_controls = String::new();
            for f in &sm_fields {
                let field = &f.name;
                let field_upper = f.name.to_uppercase();
                let (variant, labels_arg) = if labels.enabled() {
                    ("_with_labels", format!(", &l_tr_{field}_labels"))
                } else {
                    ("", String::new())
                };
                let _ = writeln!(
                    show_transition_controls,
                    "        (autumn_web::widgets::transition_controls{variant}(&paths::transition_{field}(row.id), \"{field}\", &row.{field}, {pascal_name}::__AUTUMN_SM_{field_upper}_TRANSITIONS, |to| row.can_transition_{field}_to(to), csrf, csrf_field{labels_arg}))"
                );
            }
            let show_view_fn = format!(
                r#"/// Render the {snake_name} detail page — shared by the `show` handler and
/// each state-machine transition handler's 422 re-render, so the detail-page
/// markup has a single source of truth (issue #1326).
async fn show_view(
    {show_view_locale_param}{show_view_db_param},
    row: &{pascal_name},
    flash: Markup,
    csrf: Option<&CsrfToken>,
    csrf_field: Option<&CsrfFormField>,{show_view_state_param}
) -> AutumnResult<Markup> {{
{show_label_loads}{show_view_attachment_url_binds}{show_prop_binds}{show_transition_label_binds}    let props: Vec<(&str, maud::Markup)> = vec![
{show_rows}    ];
    Ok({layout_fn}({show_view_title}, {cp_show}flash, html! {{
        h1 {{ {show_view_heading} }}
        (autumn_web::widgets::property_list(&props))
{show_view_json_ld}{show_transition_controls}        (autumn_web::a11y::Link::new(paths::index(), {back_to_list}))
        " "
        (autumn_web::a11y::Link::new(paths::edit(row.id), {edit_link_text})){show_parent_backlink}
    }}))
}}"#
            );
            let show_handler = format!(
                r#"/// `GET /{plural}/{{id}}` — show one {snake_name}.
#[get("/{plural}/{{id}}")]
pub async fn show(
    {locale_param}id: Path<{id_rust}>,
    mut db: {db_ty},
    flash: Flash,
    csrf: Option<CsrfToken>,
    csrf_field: Option<CsrfFormField>,{show_state_param_line}
) -> AutumnResult<Markup> {{
    let row: {pascal_name} = {plural}::table
        .find(*id)
        .select({pascal_name}::as_select())
        .first(&mut *db)
        .await
        .map_err(AutumnError::not_found)?;
{show_authz_call}    show_view({show_view_locale_arg}db, &row, {flash_arg}, csrf.as_ref(), csrf_field.as_ref(){show_view_state_arg_call}).await
}}"#
            );
            // A transition mutates an existing row, so with policy wiring on it must
            // record-authorize the actor against the loaded row with the `"update"` action
            // before writing. Otherwise anyone who knows a row's id could change its state
            // (IDOR, #1326). Same preamble as `update`/`destroy`.
            //
            // With attachments, `show_view` needs the app state to sign file URLs (#1236). The
            // authorize wiring already injects one; under `--no-policy` the handler adds its
            // own. Either binding shape coerces to `&AppState`.
            let transition_authz_params = if authorize {
                "    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,\n    session: autumn_web::session::Session,\n"
            } else if has_attachments {
                "    state: autumn_web::extract::State<autumn_web::AppState>,\n"
            } else {
                ""
            };
            let transition_authz_call = if authorize {
                format!(
                    "    autumn_web::authorization::authorize::<{pascal_name}>(&state, &session, \"update\", &row).await?;\n"
                )
            } else {
                String::new()
            };
            // A transition is a read-modify-write, so with a lock column it becomes a
            // compare-and-swap against the version it read (#1318):
            //   * the guard stops two concurrent transitions out of the same state from both
            //     committing (each passes the legality check against its own stale row);
            //   * the bump makes the transition visible to edit forms opened before it, so
            //     their save gets the 409 conflict instead of silently overwriting.
            //
            // Without a lock column every fragment is empty, tuple parentheses included, so
            // `.set(...)` stays a single expression.
            let (transition_set_open, transition_lock_bump, transition_set_close) =
                if lock_version.is_some() {
                    (
                        "(",
                        format!(", {plural}::lock_version.eq({plural}::lock_version + 1)"),
                        ")",
                    )
                } else {
                    ("", String::new(), "")
                };
            let transition_update_bind = if lock_version.is_some() {
                "let updated = "
            } else {
                ""
            };
            let transition_lock_filter = lock_version.map_or_else(String::new, |_| {
                format!(".filter({plural}::lock_version.eq(row.lock_version))")
            });
            // Zero rows updated means the version moved or the row was deleted. The block
            // re-reads to tell them apart: 409 re-rendering the current row (its legal edges
            // may have changed), or 404 if it is gone.
            //
            // The re-read row must be re-authorized before rendering: the earlier check ran
            // against this request's snapshot, and a record policy can depend on mutable row
            // data (the generated owner policy does), so the concurrent write may have moved the
            // row out of this actor's reach. Empty without a policy.
            let transition_conflict_reauthz = if authorize {
                format!(
                    "                autumn_web::authorization::authorize::<{pascal_name}>(&state, &session, \"update\", &current).await?;\n"
                )
            } else {
                String::new()
            };
            let transition_conflict_block = lock_version.map_or_else(String::new, |_| {
                format!(
                    "            if updated == 0 {{\n                \
                     // Zero rows is ambiguous — the version moved on, or the row\n                \
                     // is gone entirely. Re-read to tell them apart, exactly as the\n                \
                     // `update` handler does: a 409 for a record someone else\n                \
                     // changed, a 404 for one that no longer exists. Without this a\n                \
                     // concurrent delete would render a conflict page for a row that\n                \
                     // cannot be reloaded.\n                \
                     let current: Option<{pascal_name}> = {plural}::table\n                    \
                     .find(*id)\n                    \
                     .select({pascal_name}::as_select())\n                    \
                     .first(&mut *db)\n                    \
                     .await\n                    \
                     .optional()?;\n                \
                     let Some(current) = current else {{\n                    \
                     return Err(AutumnError::not_found_msg(format!(\n                        \
                     \"{pascal_name} with id {{}} not found\", *id\n                    \
                     )));\n                \
                     }};\n\
                     {transition_conflict_reauthz}                \
                     flash.error({flash_stale}).await;\n                \
                     // Render the row as it NOW stands, not the snapshot this\n                \
                     // request loaded: the reader is deciding again, and the legal\n                \
                     // transitions may well be different from the ones they saw.\n                \
                     let view = show_view(\n                    \
                     {show_view_locale_arg_multiline}db,\n                    \
                     &current,\n                    \
                     flash_messages(&flash.consume().await),\n                    \
                     csrf.as_ref(),\n                    \
                     csrf_field.as_ref(){show_view_state_arg_call},\n                \
                     )\n                \
                     .await?;\n                \
                     return Ok((autumn_web::reexports::http::StatusCode::CONFLICT, view).into_response());\n            \
                     }}\n"
                )
            });
            let mut transition_handlers = String::new();
            for f in &sm_fields {
                let field = &f.name;
                // Keyed per field: a model can have several state-machine columns, and
                // "Post status updated" and "Post visibility updated" are different sentences.
                let flash_transitioned = labels.lit(
                    &format!("{snake_name}.flash.{field}_updated"),
                    &format!("{pascal_name} {field} updated"),
                );
                // `err`'s Display is hardcoded English from autumn-macros, so under `--i18n`
                // the rejection flash uses a translated message instead (#1349). One shared
                // key: which edge was refused is developer detail, not something a user can act on.
                let flash_rejected = labels.expr(
                    "common.transition.rejected",
                    "That change is not allowed from the current state.",
                    "err.to_string()",
                    &[],
                );
                let handler = format!(
                    r#"/// `POST /{plural}/{{id}}/transitions/{field}` — apply a `{field}` state
/// transition (issue #1326). A legal edge persists the new `{field}` value and
/// redirects to the detail page; an illegal edge (or a rejected guard)
/// re-renders that page at 422 with the record left unchanged.
#[secured]
#[post("/{plural}/{{id}}/transitions/{field}")]
pub async fn transition_{field}(
    {locale_param}id: Path<{id_rust}>,
    mut db: {db_ty},
    flash: Flash,
    csrf: Option<CsrfToken>,
    csrf_field: Option<CsrfFormField>,
{transition_authz_params}    body: Bytes,
) -> AutumnResult<autumn_web::reexports::axum::response::Response> {{
    use autumn_web::reexports::axum::response::IntoResponse as _;
    let row: {pascal_name} = {plural}::table
        .find(*id)
        .select({pascal_name}::as_select())
        .first(&mut *db)
        .await
        .map_err(AutumnError::not_found)?;
{transition_authz_call}    let submitted: std::collections::HashMap<String, String> =
        url::form_urlencoded::parse(body.as_ref()).into_owned().collect();
    let target = submitted.get("{field}").cloned().unwrap_or_default();
    match row.transition_{field}_to(&target) {{
        Ok(new_state) => {{
            {transition_update_bind}diesel::update({plural}::table.find(*id){transition_lock_filter})
                .set({transition_set_open}{plural}::{field}.eq(new_state){transition_lock_bump}{transition_set_close})
                .execute(&mut *db)
                .await?;
{transition_conflict_block}            flash.success({flash_transitioned}).await;
            Ok(autumn_web::Redirect::to(&paths::show(*id)).into_response())
        }}
        Err(err) => {{
            flash.error({flash_rejected}).await;
            let view = show_view(
                {show_view_locale_arg_multiline}db,
                &row,
                flash_messages(&flash.consume().await),
                csrf.as_ref(),
                csrf_field.as_ref(){show_view_state_arg_call},
            )
            .await?;
            Ok((autumn_web::reexports::http::StatusCode::UNPROCESSABLE_ENTITY, view).into_response())
        }}
    }}
}}"#
                );
                if !transition_handlers.is_empty() {
                    transition_handlers.push_str("\n\n");
                }
                transition_handlers.push_str(&handler);
            }
            format!("\n\n{show_view_fn}\n\n{show_handler}\n\n{transition_handlers}\n")
        } else {
            format!(
                r#"

/// `GET /{plural}/{{{id_url_segment}}}` — show one {snake_name}.
#[get("/{plural}/{{{id_url_segment}}}")]
pub async fn show({locale_param_inline}{id_param_decl}, mut db: {db_ty}, flash: Flash{show_state_param}) -> AutumnResult<Markup> {{
    let row: {pascal_name} = {plural}::table
        .{find_expr}
        .select({pascal_name}::as_select())
        .first(&mut *db)
        .await
        .map_err(AutumnError::not_found)?;
{show_authz_call}{show_label_loads}{show_attachment_url_binds}{show_prop_binds}    let props: Vec<(&str, maud::Markup)> = vec![
{show_rows}    ];
    Ok({layout_fn}({show_title}, {cp_show}{flash_arg}, html! {{
        h1 {{ {show_heading} }}
        (autumn_web::widgets::property_list(&props))
{show_json_ld}        (autumn_web::a11y::Link::new(paths::index(), {back_to_list}))
        " "
        (autumn_web::a11y::Link::new(paths::edit({route_key_display_expr}), {edit_link_text})){show_parent_backlink}
    }}))
}}
"#
            )
        };
        format!(
            r#"

fn csrf_input(csrf: Option<&CsrfToken>, field: Option<&CsrfFormField>) -> Markup {{
    let csrf_field_name = field.map(|field| field.0.as_str()).unwrap_or("_csrf");
    html! {{
        @if let Some(csrf) = csrf {{
            input type="hidden" name=(csrf_field_name) value=(csrf.token());
        }}
    }}
}}

/// Emit the hidden one-time submit-token field (issue #1360). Consumed once by
/// the framework's `SubmitTokenLayer`, so a double-click or Back→resubmit
/// replays the first response instead of creating a duplicate row. The field
/// name follows `security.submit_token.field_name` (default `_submit_token`) so
/// a customised name still matches what the layer scans for.
fn submit_token_input(submit_token: Option<&SubmitToken>, field: Option<&SubmitFormField>) -> Markup {{
    let submit_field_name = field.map(|field| field.0.as_str()).unwrap_or("_submit_token");
    html! {{
        @if let Some(submit_token) = submit_token {{
            input type="hidden" name=(submit_field_name) value=(submit_token.token());
        }}
    }}
}}
{bulk_ids_parser}{attachment_read_back_helpers}{private_layout}
{index_handler}{bulk_delete_fn}{export_csv_fn}{csv_import_fn}{trash_section}{reorder_section}{show_section}{json_ld_section}
/// `GET /{plural}/new` — render the new-{snake_name} form.
#[secured]
#[get("/{plural}/new", name = "new")]
pub async fn new_form(
    {locale_param}{new_form_db_param}flash: Flash,
    csrf: Option<CsrfToken>,
    csrf_field: Option<CsrfFormField>,
    submit_token: Option<SubmitToken>,
    submit_field: Option<SubmitFormField>,
) -> AutumnResult<Markup> {{
    let changeset = Changeset::new({pascal_name}Form::default());
    Ok({new_form_body})
}}

{unique_constraints_const}{create_fn}
/// `GET /{plural}/{{{id_url_segment}}}/edit` — render the edit form. Submission goes to
/// the `update` handler below as a plain HTML POST (browsers can't submit
/// PUT directly without JS); the auto-generated JSON `PUT /api/{plural}/{{id}}`
/// remains available for API clients.
#[secured]
#[get("/{plural}/{{{id_url_segment}}}/edit", name = "edit")]
pub async fn edit_form(
    {locale_param}{id_param_decl},
    mut db: {db_ty},
    flash: Flash,
    csrf: Option<CsrfToken>,
    csrf_field: Option<CsrfFormField>,
    submit_token: Option<SubmitToken>,
    submit_field: Option<SubmitFormField>,{edit_destroy_authz_params}{edit_form_state_param}
) -> AutumnResult<Markup> {{
    let row: {pascal_name} = {plural}::table
        .{find_expr}
        .select({pascal_name}::as_select())
        .first(&mut *db)
        .await
        .map_err(AutumnError::not_found)?;
    {authz_edit_call}let changeset = Changeset::new({pascal_name}Form::from(&row));
    {edit_lock_binds}{edit_current_bind}Ok({edit_form_body})
}}

{update_fn}
/// `POST /{plural}/{{{id_url_segment}}}/delete` — delete a row, then redirect to the list.
/// Browsers can't submit `DELETE` without JS, so the show page's delete button
/// posts here; the JSON `DELETE /api/{plural}/{{id}}` stays available for API
/// clients via the auto-generated repository handler. Honours the resource's
/// soft-delete configuration (marks `deleted_at` when `--soft-delete` is set).
#[secured]
#[post("/{plural}/{{{id_url_segment}}}/delete", name = "delete")]
pub async fn destroy(
    {locale_param}{id_param_decl},
    {destroy_signature_arg},
    flash: Flash,
) -> AutumnResult<autumn_web::Redirect> {{
    {authz_destroy_preamble}{destroy_stmt}
    if deleted == 0 {{
        return Err(AutumnError::not_found_msg(format!(
            "{pascal_name} with id {{}} not found", {id_value_expr}
        )));
    }}
    flash.success({flash_destroyed}).await;
    Ok(autumn_web::Redirect::to(&paths::index()))
}}

{form_struct}
{parse_datetime_helper}{bytea_helpers}
{into_new_fn}

{from_row_impl}

{form_model_impl}

{form_for_helper}{decode_form_sig} {{
    let pairs: Vec<_> = url::form_urlencoded::parse(body.as_ref())
        .filter(|(key, value)| !(value.is_empty() && is_nullable_form_field(key)))
        .collect();
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().map(|(key, value)| (key.as_ref(), value.as_ref())))
        .finish();

    let form: {pascal_name}Form = serde_urlencoded::from_str(&encoded)
        .map_err(|err| AutumnError::bad_request_msg(format!("invalid form submission: {{err}}")))?;

    Ok(form)
}}

fn is_nullable_form_field({nullable_form_field_param}: &str) -> bool {{
    {nullable_field_match}
}}
{lock_version_parser}"#
        )
    } + &if live {
        format!(
            r#"

/// `GET /{plural}/events` — Server-Sent Events stream for live updates.
#[get("/{plural}/events")]
pub async fn events(
    state: autumn_web::extract::State<autumn_web::AppState>,
) -> impl autumn_web::reexports::axum::response::IntoResponse {{
    autumn_web::sse::stream(&state, "{plural}")
}}"#
        )
    } else {
        String::new()
    } + &validate_handlers
        + &preview_handlers
        + &paths_macro
        + &search_handler
        + &nested_section
        + &attachment_read_back_unit_tests;
    drop_unused_csrf_input(file)
}

/// The generated `csrf_input` helper, exactly as `render_routes_file` emits it.
const CSRF_INPUT_FN: &str = r#"
fn csrf_input(csrf: Option<&CsrfToken>, field: Option<&CsrfFormField>) -> Markup {
    let csrf_field_name = field.map(|field| field.0.as_str()).unwrap_or("_csrf");
    html! {
        @if let Some(csrf) = csrf {
            input type="hidden" name=(csrf_field_name) value=(csrf.token());
        }
    }
}
"#;

/// Remove the `csrf_input` helper from a routes file that never calls it, so the
/// app does not start with a dead-code warning. Its callers depend on the flags
/// (`--live`, `--soft-delete`, `--reorder`, `--import`); the default edit page's
/// delete renders its own CSRF field through `confirm_action`.
fn drop_unused_csrf_input(file: String) -> String {
    if file.matches("csrf_input(").count() > 1 {
        return file;
    }
    file.replacen(CSRF_INPUT_FN, "", 1)
}
