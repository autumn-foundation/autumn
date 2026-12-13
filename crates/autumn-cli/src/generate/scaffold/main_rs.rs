//! Render the `src/main.rs` route entries and the submit-token exemptions.

/// The routes one scaffolded resource mounts in `src/main.rs`.
pub(super) enum ResourceRoutes<'a> {
    /// `--api`: the JSON handlers of the repository.
    Api {
        /// `--live`: the SSE stream.
        live: bool,
    },
    /// The HTML routes module.
    Html(HtmlRoutes<'a>),
}

/// The optional route families of an HTML resource. Each is gated exactly
/// like its handler in `render_routes_file`: mounting a handler the module
/// never emitted fails the generated app's build.
#[derive(Clone, Copy)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "one independent switch per optional route family, not a state machine"
)]
pub(super) struct HtmlRoutes<'a> {
    /// `--live`: the SSE events route.
    pub(super) live: bool,
    /// #1319: full-text search results.
    pub(super) search: bool,
    /// #1312: bulk delete.
    pub(super) bulk_delete: bool,
    /// #1315: CSV export.
    pub(super) export_csv: bool,
    /// #1393: `--import` mounts the CSV upload form and its preview/commit handler.
    pub(super) import_csv: bool,
    /// #1332: `--soft-delete` mounts the trash view and its restore/purge controls.
    pub(super) trash: bool,
    /// #1358: a `position` field mounts `move_up`/`move_down`.
    pub(super) reorder: bool,
    /// #1323: `--belongs-to` mounts the two nested handlers beside the flat seven.
    pub(super) nested: bool,
    /// Fields with an inline-validation route.
    pub(super) validated_field_names: &'a [String],
    /// State-machine fields, one transition route each.
    pub(super) sm_field_names: &'a [String],
    /// `richtext` fields, one preview route each.
    pub(super) rich_text_field_names: &'a [String],
}

pub(super) fn main_route_entries(
    plural: &str,
    snake_name: &str,
    routes: &ResourceRoutes<'_>,
) -> Vec<String> {
    match routes {
        ResourceRoutes::Api { live } => api_route_entries(snake_name, *live),
        ResourceRoutes::Html(html) => html_route_entries(plural, snake_name, html),
    }
}

fn api_route_entries(snake_name: &str, live: bool) -> Vec<String> {
    let mut entries = vec![
        format!("repositories::{snake_name}::{snake_name}_api_list"),
        format!("repositories::{snake_name}::{snake_name}_api_get"),
        format!("repositories::{snake_name}::{snake_name}_api_create"),
        format!("repositories::{snake_name}::{snake_name}_api_update"),
        format!("repositories::{snake_name}::{snake_name}_api_delete"),
    ];
    if live {
        entries.push(format!("repositories::{snake_name}::stream"));
    }
    entries
}

fn html_route_entries(plural: &str, snake_name: &str, routes: &HtmlRoutes<'_>) -> Vec<String> {
    let HtmlRoutes {
        live,
        search,
        bulk_delete,
        export_csv,
        import_csv,
        trash,
        reorder,
        nested,
        validated_field_names,
        sm_field_names,
        rich_text_field_names,
    } = *routes;
    let mut entries = vec![
        format!("routes::{plural}::index"),
        format!("routes::{plural}::show"),
        format!("routes::{plural}::new_form"),
        format!("routes::{plural}::create"),
        format!("routes::{plural}::edit_form"),
        format!("routes::{plural}::update"),
        format!("routes::{plural}::destroy"),
    ];
    // #1312: bulk delete, right after the per-row `destroy`.
    if bulk_delete {
        entries.push(format!("routes::{plural}::bulk_delete"));
    }
    // #1315: CSV export.
    if export_csv {
        entries.push(format!("routes::{plural}::export_csv"));
    }
    // #1393: CSV import form and handler.
    if import_csv {
        entries.push(format!("routes::{plural}::import_form"));
        entries.push(format!("routes::{plural}::import"));
    }
    // #1332: the trash view and its per-row restore/purge controls.
    if trash {
        entries.push(format!("routes::{plural}::trash"));
        entries.push(format!("routes::{plural}::restore"));
        entries.push(format!("routes::{plural}::purge"));
    }
    // #1358: reorder controls.
    if reorder {
        entries.push(format!("routes::{plural}::move_up"));
        entries.push(format!("routes::{plural}::move_down"));
    }
    if live {
        entries.push(format!("routes::{plural}::events"));
    }
    // #1319: full-text search results (never set for live variants).
    if search {
        entries.push(format!("routes::{plural}::search"));
    }
    for field_name in validated_field_names {
        entries.push(format!("routes::{plural}::validate_{field_name}"));
    }
    // #1326: one transition handler per state-machine field, the target of the show page's
    // `transition_controls` forms.
    for field_name in sm_field_names {
        entries.push(format!("routes::{plural}::transition_{field_name}"));
    }
    // #1255: one live-preview fragment handler per `richtext` column.
    for field_name in rich_text_field_names {
        entries.push(format!("routes::{plural}::preview_{field_name}"));
    }
    // #1323: the nested read/create pair.
    if nested {
        entries.push(format!("routes::{plural}::nested_index"));
        entries.push(format!("routes::{plural}::nested_create"));
    }
    entries.push(format!("repositories::{snake_name}::{snake_name}_api_list"));
    entries.push(format!("repositories::{snake_name}::{snake_name}_api_get"));
    entries
}

/// The submit-token exempt-path prefix for one family of a resource's
/// form-echoing POST routes.
///
/// `segment` is `"validate"` for the `--live-validation` inline-validation
/// routes (`POST /{plural}/validate/{field}`, issue #1360) or `"preview"` for a
/// `richtext` column's live Markdown preview (`POST /{plural}/preview/{field}`,
/// issue #1255). Either prefix exempts every route in its family at once (the
/// guard matches `exempt_paths` by prefix — an exact match, a prefix ending in
/// `/`, or a prefix whose remainder begins with `/`, so `/{plural}/validate`
/// covers `/{plural}/validate/title`, `/{plural}/validate/body`, … without
/// touching the guarded `POST /{plural}` create route).
pub(super) fn submit_token_exempt_prefix(plural: &str, segment: &str) -> String {
    format!("/{plural}/{segment}")
}

/// The `(start, end)` line span of a top-level `[header]` TOML table — the
/// header line through the last line before the next top-level `[...]` header
/// or EOF. `None` when `header` is absent. Mirrors the auth generator's
/// equivalent so submit-token exemptions merge into an existing block instead
/// of emitting a duplicate table.
pub(super) fn toml_table_block_range(lines: &[&str], header: &str) -> Option<(usize, usize)> {
    let start = lines.iter().position(|l| l.trim() == header)?;
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |rel| start + 1 + rel);
    Some((start, end))
}

/// Ensure `/{plural}/{segment}` is listed under `[security.submit_token]
/// exempt_paths` so a scaffold's form-echoing POSTs (inline validation,
/// issue #1360; richtext preview, issue #1255) never consume the one-time
/// submit token.
///
/// This is the route-based, field-name-agnostic half of the fix: the
/// `hx-params="not _submit_token"` markup filter only strips the DEFAULT field
/// name, so an app that customises `security.submit_token.field_name` would
/// otherwise still leak the token into the validation POST and have the real
/// create/update submit replay a validation fragment. Exempting the route makes
/// it robust regardless of the configured field name.
///
/// Returns `Some(updated_toml)` only when it actually inserts the exemption, and
/// `None` when the file is left unchanged — the prefix is already present, or
/// the `exempt_paths` array is too malformed to parse. Callers must gate BOTH
/// the plan's modify action AND the destroy-time ownership revert on `Some`:
/// recording a revert for a no-op would let `autumn destroy` delete a
/// preexisting, user-owned exemption we never added.
///
/// Handles three shapes — no `[security.submit_token]` table (append a fresh
/// one), a table without an `exempt_paths` key (insert the key after the
/// header), and a table whose `exempt_paths` array is merged in place.
pub(super) fn append_submit_token_exempt_to_toml(
    existing: &str,
    plural: &str,
    segment: &str,
) -> Option<String> {
    use toml_edit::{Array, DocumentMut, Item, Table, Value};

    let exempt = submit_token_exempt_prefix(plural, segment);

    // `toml_edit` keeps comments, ordering and array layout. An unparseable config is left
    // untouched and unowned rather than edited as raw text.
    let mut doc = existing.parse::<DocumentMut>().ok()?;

    // A newly created `[security]` is implicit, so only the dotted `[security.submit_token]`
    // header renders, not an empty `[security]` table.
    let security_missing = !doc.as_table().contains_key("security");
    let security = doc
        .as_table_mut()
        .entry("security")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()?;
    if security_missing {
        security.set_implicit(true);
    }
    let submit_token = security
        .entry("submit_token")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()?;

    let array = submit_token
        .entry("exempt_paths")
        .or_insert_with(|| Item::Value(Value::Array(Array::new())))
        .as_array_mut()?;

    // Already listed: return `None` so `autumn destroy` never deletes a user-owned exemption.
    if array.iter().any(|v| v.as_str() == Some(exempt.as_str())) {
        return None;
    }

    array.push(exempt.as_str());

    Some(doc.to_string())
}

/// Inverse of [`append_submit_token_exempt_to_toml`] (`autumn
/// destroy`, issue #1048): remove `/{plural}/{segment}` from
/// `[security.submit_token] exempt_paths`, dropping the whole block if that
/// leaves an empty freshly-generated `exempt_paths = [...]` as its only key.
///
/// Conservative: only touches an `exempt_paths` array that still contains the
/// exact prefix this generator inserts, never a hand-edited value.
pub(in crate::generate) fn remove_submit_token_exempt_from_toml(
    existing: &str,
    plural: &str,
    segment: &str,
) -> String {
    const HEADER: &str = "[security.submit_token]";
    let exempt = submit_token_exempt_prefix(plural, segment);
    let quoted = format!("\"{exempt}\"");

    let lines: Vec<&str> = existing.lines().collect();
    let Some((start, end)) = toml_table_block_range(&lines, HEADER) else {
        return existing.to_owned();
    };
    let Some(key_idx) = lines[start + 1..end]
        .iter()
        .position(|l| l.trim_start().starts_with("exempt_paths"))
        .map(|rel| start + 1 + rel)
    else {
        return existing.to_owned();
    };
    let close_idx = (key_idx..end)
        .find(|&i| lines[i].contains(']'))
        .unwrap_or(key_idx);
    let joined: String = lines[key_idx..=close_idx].join("\n");
    let (Some(open), Some(close)) = (joined.find('['), joined.rfind(']')) else {
        return existing.to_owned();
    };
    let inner = &joined[open + 1..close];
    if !inner.contains(&quoted) {
        return existing.to_owned();
    }
    let remaining: Vec<String> = inner
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty() && *item != quoted)
        .map(str::to_owned)
        .collect();

    let mut out_lines: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    if remaining.is_empty() {
        // Remove the key, and the whole table if the key was its only content.
        let block_only_our_key = (start + 1..end).all(|i| {
            i == key_idx || (key_idx..=close_idx).contains(&i) || lines[i].trim().is_empty()
        });
        if block_only_our_key {
            out_lines.splice(start..end, std::iter::empty::<String>());
        } else {
            out_lines.splice(key_idx..=close_idx, std::iter::empty::<String>());
        }
    } else {
        let rebuilt = format!(
            "{}[{}]{}",
            &joined[..open],
            remaining.join(", "),
            &joined[close + 1..]
        );
        out_lines.splice(key_idx..=close_idx, std::iter::once(rebuilt));
    }

    let mut out = out_lines.join("\n");
    // Collapse blank lines doubled by removing the block.
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    if existing.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}
