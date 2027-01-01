//! HTML for the web, through autumn-ui's widgets.
//!
//! [`render`] turns a [`View`] into markup. A card and a button are
//! autumn-ui's own widgets, so they look and behave like every other Autumn
//! page. Layout comes from the classes in [`VIEW_CSS`]; the markup carries no
//! inline style, so a page passes a strict `style-src 'self'` policy.
//!
//! A button posts its action with htmx. It sends the action as `hx-vals`:
//! `_action` holds the name and `f.<field>` holds each field.
//! [`action_from_form`] reads those pairs back. The server answers with
//! [`outcome_fragments`]: each replaced region as an out-of-band swap, so one
//! press can update several parts of the page.
//!
//! A form posts the same way, with each input named `f.<name>`, so the typed
//! text arrives as fields of the form's action. An action that is not finished
//! ([`Pending::Load`]) adds an element that posts the rest of it as soon as
//! htmx swaps it in, and one that asks the user first ([`Pending::Confirm`])
//! asks with `hx-confirm`. None of these needs a script of its own. Only the
//! checkbox that picks every row of a table does: [`VIEW_JS`].
//!
//! ```
//! use autumn_view::html::{HtmlOptions, render};
//! use autumn_view::{ActionRef, Key, button, region};
//!
//! let view = region(Key::new("count")?, button("Clear", ActionRef::new("clear")?));
//! let html = render(&view, &HtmlOptions::default())?.into_string();
//! assert!(html.contains(r#"id="view-region-count""#));
//! assert!(html.contains(r#"hx-post="/_view/action""#));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use autumn_ui::links::{LinkToOptions, link_to_with};
use autumn_ui::widgets::{
    ButtonConfig, ButtonVariant, CardConfig, CollapsibleConfig, button, card, collapsible_with,
    empty_state, stat_card,
};
use maud::{Html, html};

use crate::action::{ActionRef, CHECKED};
use crate::key::{Key, KeyError};
use crate::outcome::{ActionOutcome, Effect, Pending};
use crate::token::{Level, Space, Tone, Variant};
use crate::view::{
    Choice, Column, Format, Order, Picks, Sort, TableRow, View, ViewError, accessible_name,
    all_picked,
};

/// The form field that holds an action's name.
pub const ACTION_FIELD: &str = "_action";

/// The prefix of the form field that holds one action field, as in `f.id`.
pub const FIELD_PREFIX: &str = "f.";

/// The prefix of the form field that holds the key of one picked row, as in
/// `p.ids`. A form sends it once for each picked row, and [`action_from_form`]
/// makes one action field of them.
pub const PICK_PREFIX: &str = "p.";

/// How each post swaps its answer: the out-of-band regions are all of it, and
/// they work at once.
///
/// htmx wires up what it swaps in after a settle delay, 20 ms by default. A
/// browser focuses an `autofocus` input before that, so Enter would submit
/// the new form without htmx and leave the page.
const SWAP: &str = "none settle:0ms";

/// The class of a table, whose look [`VIEW_CSS`] holds.
const TABLE_CLASS: &str = "autumn-view-table";

/// Served path of [`VIEW_CSS`].
pub const VIEW_CSS_PATH: &str = "/static/css/autumn-view.css";

/// Served path of [`VIEW_JS`].
pub const VIEW_JS_PATH: &str = "/static/js/autumn-view.js";

/// The script behind the checkbox that picks every row of a table.
///
/// HTML has no such checkbox. Link the script with `defer` on a page that has
/// a [`pick_table`](crate::pick_table). It listens on the document, so a table
/// that htmx swaps in works at once, and it needs no inline script, so it runs
/// under `script-src 'self'`. Without it a user picks each row.
pub const VIEW_JS: &str = include_str!("html/pick_all.js");

/// The layout rules the rendered markup uses.
///
/// It covers stacks, rows, gaps, text tones, bare lists, where a form's inputs
/// sit, and a plain look for tables and the details in them. Colors and sizes
/// come from the custom properties in autumn-ui's `tokens.css`, which
/// autumn-ui's widget stylesheet declares. Link it after that stylesheet.
pub const VIEW_CSS: &str = "\
.autumn-view-stack{display:flex;flex-direction:column}
.autumn-view-row{display:flex;flex-direction:row;flex-wrap:wrap;align-items:center}
.autumn-view-gap-none{gap:0}
.autumn-view-gap-xs{gap:var(--space-1)}
.autumn-view-gap-sm{gap:var(--space-2)}
.autumn-view-gap-md{gap:var(--space-4)}
.autumn-view-gap-lg{gap:var(--space-6)}
.autumn-view-gap-xl{gap:var(--space-8)}
.autumn-view-heading,.autumn-view-text{margin:0}
.autumn-view-muted{color:var(--text-muted)}
.autumn-view-note{flex:none;color:var(--text-muted);font-size:var(--font-size-sm)}
.autumn-view-strong{font-weight:var(--font-weight-semibold)}
.autumn-view-warning{color:var(--warning-text)}
.autumn-view-details .autumn-collapsible__body{overflow-wrap:anywhere}
.autumn-view-details .autumn-collapsible__body>.autumn-view-text{white-space:pre-wrap}
.autumn-view-table .autumn-view-details{border:0;background:none;overflow:visible}
.autumn-view-table .autumn-view-details .autumn-collapsible__summary{padding:0;font-weight:inherit}
.autumn-view-table .autumn-view-details .autumn-collapsible__summary:focus-visible{outline-offset:2px}
.autumn-view-table .autumn-view-details .autumn-collapsible__body{padding:var(--space-2) 0 0}
.autumn-view-list{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:var(--space-2)}
.autumn-view-table{width:100%;border-collapse:collapse;font-size:var(--font-size-sm)}
.autumn-view-table th,.autumn-view-table td{padding:var(--space-2);text-align:left;vertical-align:top;border-bottom:1px solid var(--border)}
.autumn-view-table th{color:var(--text-muted);font-weight:var(--font-weight-medium)}
.autumn-view-table th a{color:inherit;text-decoration:none}
.autumn-view-table th a:hover{text-decoration:underline}
.autumn-view-table .autumn-view-pick{width:1%}
.autumn-view-form .autumn-field{margin-bottom:0}
.autumn-view-form .autumn-field__input{box-sizing:border-box}
.autumn-view-form textarea.autumn-field__input{resize:vertical;font-family:inherit}
.autumn-view-form textarea.autumn-view-code{font-family:var(--font-mono)}
.autumn-view-form .autumn-view-row{align-items:flex-end}
.autumn-view-row>.autumn-field{flex:1 1 12rem}
";

/// Where a rendered page sends its actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HtmlOptions<'a> {
    /// The path each button posts to. The default is
    /// [`DEFAULT_ACTION_PATH`](crate::DEFAULT_ACTION_PATH), `/_view/action`.
    pub action_path: &'a str,
}

impl Default for HtmlOptions<'_> {
    fn default() -> Self {
        Self {
            action_path: crate::action::DEFAULT_ACTION_PATH,
        }
    }
}

/// Render a view as HTML.
///
/// # Errors
///
/// The first [`ViewError`] [`View::check`] finds.
pub fn render(view: &View, opts: &HtmlOptions<'_>) -> Result<Html, ViewError> {
    view.check()?;
    node(view, Context::new(opts))
}

/// Render an action's replaced regions as htmx out-of-band swaps.
///
/// Each region is written with the id and class [`render`] gives it, plus
/// `hx-swap-oob="outerHTML"`, so htmx swaps it in place of the region already
/// on the page. A button posts with `hx-swap="none settle:0ms"`, so these swaps are the
/// whole answer.
///
/// The input a first [`Effect::Focus`] names gets `autofocus`, which htmx
/// honors in what it swaps in. A [`Pending`] step adds a hidden element to
/// the last region that posts the rest of the action when it is swapped in.
/// For a [`Pending::Confirm`], htmx asks the user first and posts nothing on a
/// no. htmx keeps no copy of a page with that element, so a user who comes back
/// to it gets a new page, and the step does not run again.
/// htmx swaps no error status, so a handler answers a load that failed with
/// an outcome that says so, or the region keeps its loading text.
///
/// # Errors
///
/// The first [`ViewError`] [`ActionOutcome::check`] finds.
pub fn outcome_fragments(
    outcome: &ActionOutcome,
    opts: &HtmlOptions<'_>,
) -> Result<Html, ViewError> {
    outcome.check()?;
    let mut context = Context::new(opts);
    if let Some(Effect::Focus { form, input }) = outcome.effects.first() {
        context.focus = Some((form, input));
    }
    let mut out = String::new();
    for (i, replaced) in outcome.replaced.iter().enumerate() {
        let child = node(&replaced.view, context)?;
        let last = i + 1 == outcome.replaced.len();
        let pending = outcome.pending.as_ref().filter(|_| last);
        let fragment = html! {
            div id=(region_id(&replaced.key)) class="autumn-view-region" hx-swap-oob="outerHTML" {
                (child)
                @if let Some(pending) = pending {
                    span class="autumn-view-pending" hidden hx-post=(opts.action_path)
                        hx-trigger="load" hx-confirm=[question(pending)] hx-history="false"
                        hx-swap=(SWAP)
                        hx-vals=(hx_vals(pending.resume())) {}
                }
            }
        };
        out.push_str(&fragment.into_string());
    }
    Ok(Html::from_already_escaped(out))
}

/// What a pending step asks the user.
const fn question(pending: &Pending) -> Option<&str> {
    match pending {
        Pending::Load { .. } => None,
        Pending::Confirm { question, .. } => Some(question.as_str()),
    }
}

/// The htmx response headers for an outcome's effects.
///
/// [`Effect::Navigate`] becomes `HX-Location`. [`Effect::Focus`] has no
/// header: [`outcome_fragments`] writes it. A navigate's message has none
/// either: the app keeps [`ActionOutcome::message`] for the next page. Only the first effect is
/// mapped: the client stops at the first effect, and a page can go to only
/// one place. Every value is printable ASCII, so it is a valid header value.
///
/// # Errors
///
/// The first [`ViewError`] [`ActionOutcome::check`] finds, such as a
/// navigate path on another site.
pub fn htmx_headers(outcome: &ActionOutcome) -> Result<Vec<(&'static str, String)>, ViewError> {
    outcome.check()?;
    Ok(outcome
        .effects
        .first()
        .and_then(|effect| match effect {
            Effect::Navigate { path, .. } => Some(("HX-Location", path.clone())),
            Effect::Focus { .. } => None,
        })
        .into_iter()
        .collect())
}

/// Why a posted form did not decode into an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormError {
    /// The form has no `_action` field.
    MissingAction,
    /// The form names the action, or one field, more than once.
    Repeated(String),
    /// The name, a field name or a value breaks [`ActionRef`]'s rules.
    Invalid(KeyError),
}

impl fmt::Display for FormError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingAction => write!(f, "the form has no {ACTION_FIELD:?} field"),
            Self::Repeated(name) => write!(f, "the form sends {name:?} more than once"),
            Self::Invalid(err) => write!(f, "the form's action is invalid: {err}"),
        }
    }
}

impl std::error::Error for FormError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(err) => Some(err),
            _ => None,
        }
    }
}

/// Decode the action a rendered button or form posted, from the form's decoded
/// name and value pairs.
///
/// `_action` holds the name and each `f.<field>` holds a field. Each
/// `p.<field>` holds the key of one picked row, and those of one field become
/// one value: see [`ActionRef::picked`]. Other pairs
/// are ignored: htmx, a CSRF helper or an enclosing form may add their own.
/// A name or field sent twice is refused rather than guessed at. Values are
/// taken as they are: htmx reads a text area with each line break as one `\n`,
/// as [`View::submission`] writes it.
///
/// # Errors
///
/// [`FormError`] when `_action` is missing, a pair repeats, or the result
/// breaks [`ActionRef`]'s rules.
pub fn action_from_form(
    pairs: impl IntoIterator<Item = (String, String)>,
) -> Result<ActionRef, FormError> {
    let mut name = None;
    let mut fields: Vec<(String, String)> = Vec::new();
    // The picked rows seen so far, by field.
    let mut picked: BTreeMap<String, BTreeSet<Key>> = BTreeMap::new();
    for (key, value) in pairs {
        if key == ACTION_FIELD {
            if name.replace(value).is_some() {
                return Err(FormError::Repeated(key));
            }
        } else if let Some(field) = key.strip_prefix(PICK_PREFIX) {
            let row = Key::new(value).map_err(FormError::Invalid)?;
            let rows = picked.get_mut(field);
            let sent = fields.iter_mut().find(|(seen, _)| seen == field);
            match (rows, sent) {
                (None, None) => {
                    fields.push((field.to_owned(), row.to_string()));
                    picked.insert(field.to_owned(), [row].into());
                }
                (Some(rows), Some((_, value))) if !rows.contains(&row) => {
                    value.push(' ');
                    value.push_str(row.as_str());
                    rows.insert(row);
                }
                _ => return Err(FormError::Repeated(key)),
            }
        } else if let Some(field) = key.strip_prefix(FIELD_PREFIX) {
            if fields.iter().any(|(seen, _)| seen == field) {
                return Err(FormError::Repeated(key));
            }
            fields.push((field.to_owned(), value));
        }
    }
    let mut action =
        ActionRef::new(name.ok_or(FormError::MissingAction)?).map_err(FormError::Invalid)?;
    for (field, value) in fields {
        action = action.with(field, value).map_err(FormError::Invalid)?;
    }
    Ok(action)
}

/// What a node's markup depends on besides the node.
#[derive(Clone, Copy)]
struct Context<'a> {
    opts: &'a HtmlOptions<'a>,
    /// The form and the name of the input that takes the focus.
    focus: Option<(&'a Key, &'a Key)>,
    /// The form around the node.
    form: Option<&'a Key>,
}

impl<'a> Context<'a> {
    const fn new(opts: &'a HtmlOptions<'a>) -> Self {
        Self {
            opts,
            focus: None,
            form: None,
        }
    }
}

fn node<'a>(view: &'a View, context: Context<'a>) -> Result<Html, ViewError> {
    Ok(match view {
        View::Region { key, child } => {
            let child = node(child, context)?;
            html! { div id=(region_id(key)) class="autumn-view-region" { (child) } }
        }
        View::Stack { gap, children } => {
            let children = nodes(children, context)?;
            html! { div class={ "autumn-view-stack " (gap_class(*gap)) } { (children) } }
        }
        View::Row { gap, children } => {
            let children = nodes(children, context)?;
            html! { div class={ "autumn-view-row " (gap_class(*gap)) } { (children) } }
        }
        View::Card {
            title,
            note,
            body,
            footer,
        } => titled_card(title.as_deref(), note.as_deref(), body, footer, context)?,
        View::Heading { level, text } => heading(*level, text),
        View::Text { text, tone } => paragraph(text, *tone),
        View::Button {
            label,
            about,
            variant,
            action,
            disabled,
        } => action_button(
            label,
            about.as_deref(),
            *variant,
            action,
            *disabled,
            context,
        ),
        View::Form { key, action, child } => {
            let context = Context {
                form: Some(key),
                ..context
            };
            let child = node(child, context)?;
            // `method` keeps typed text out of the URL if htmx never loads.
            html! {
                form id={ "view-form-" (key) } class="autumn-view-form" method="post"
                    hx-post=(context.opts.action_path) hx-swap=(SWAP) hx-vals=(hx_vals(action)) {
                    (child)
                }
            }
        }
        View::Input { .. } | View::Select { .. } | View::Checkbox { .. } => control(view, context)?,
        View::Submit {
            label,
            variant,
            disabled,
        } => submit_button(label, *variant, *disabled),
        View::Link {
            label,
            href,
            variant: None,
        } => html! { a class="autumn-view-link" href=(href) { (label) } },
        View::Link {
            label,
            href,
            variant: Some(variant),
        } => link_to_with(
            label,
            href,
            &LinkToOptions::new().class(link_class(*variant)),
        ),
        View::List { key, items } => {
            let mut rendered = Vec::with_capacity(items.len());
            for item in items {
                rendered.push((item_id(key, &item.key), node(&item.view, context)?));
            }
            html! {
                ul id={ "view-list-" (key) } class="autumn-view-list" {
                    @for (id, view) in &rendered {
                        li id=(id) class="autumn-view-item" { (view) }
                    }
                }
            }
        }
        View::Table {
            columns,
            picks,
            rows,
            empty,
            ..
        } => table(columns, picks.as_ref(), rows, empty, context)?,
        View::Stat { label, value } => stat_card(label, value, None),
        View::Details {
            key,
            summary,
            child,
        } => details(key, summary, &node(child, context)?),
        View::Refresh { seconds, action } => refresh(*seconds, action, context),
        View::Empty { title, body } => empty_state(title, body, None),
        View::Raw { html } => Html::from_already_escaped(html.clone()),
    })
}

/// A card through autumn-ui's widget. The footer is a row.
fn titled_card<'a>(
    title: Option<&str>,
    note: Option<&str>,
    body: &'a [View],
    footer: &'a [View],
    context: Context<'a>,
) -> Result<Html, ViewError> {
    let mut config = CardConfig::new();
    if let Some(title) = title {
        config = config.title(title);
    }
    if let Some(note) = note {
        config = config.header_action(html! { span class="autumn-view-note" { (note) } });
    }
    if !footer.is_empty() {
        let footer = nodes(footer, context)?;
        config = config.footer(html! {
            div class={ "autumn-view-row " (gap_class(Space::Sm)) } { (footer) }
        });
    }
    Ok(card(&nodes(body, context)?, &config))
}

fn heading(level: Level, text: &str) -> Html {
    match level {
        Level::H1 => html! { h1 class="autumn-view-heading" { (text) } },
        Level::H2 => html! { h2 class="autumn-view-heading" { (text) } },
        Level::H3 => html! { h3 class="autumn-view-heading" { (text) } },
    }
}

fn paragraph(text: &str, tone: Tone) -> Html {
    let class = tone_class(tone).map_or_else(
        || "autumn-view-text".to_owned(),
        |tone| format!("autumn-view-text {tone}"),
    );
    html! { p class=(class) { (text) } }
}

/// The class of a tone, or `None` for plain text.
const fn tone_class(tone: Tone) -> Option<&'static str> {
    match tone {
        Tone::Default => None,
        Tone::Muted => Some("autumn-view-muted"),
        Tone::Strong => Some("autumn-view-strong"),
        Tone::Warning => Some("autumn-view-warning"),
    }
}

/// A closed disclosure through autumn-ui's `collapsible`.
fn details(key: &Key, summary: &str, body: &Html) -> Html {
    let id = format!("view-details-{key}");
    let attrs = [("id", id.as_str())];
    let config = CollapsibleConfig::new()
        .class("autumn-view-details")
        .attrs(&attrs);
    collapsible_with(summary, body, &config)
}

/// A hidden element that posts `action` every `seconds` seconds, until a swap
/// takes it off the page. A run that comes while the last one is in flight is
/// skipped, so a slow server gets one at a time.
fn refresh(seconds: u16, action: &ActionRef, context: Context<'_>) -> Html {
    html! {
        span class="autumn-view-refresh" hidden hx-post=(context.opts.action_path)
            hx-trigger={ "every " (seconds) "s" } hx-sync="this:drop" hx-swap=(SWAP)
            hx-vals=(hx_vals(action)) {}
    }
}

/// A table in the markup of autumn-ui's `data_table`, which has no checkbox
/// for a row and builds its own sort links.
fn table<'a>(
    columns: &[Column],
    picks: Option<&Picks>,
    rows: &'a [TableRow],
    empty: &str,
    context: Context<'a>,
) -> Result<Html, ViewError> {
    let mut rendered = Vec::with_capacity(rows.len());
    for row in rows {
        let cells: Result<Vec<Html>, ViewError> =
            row.cells.iter().map(|view| cell(view, context)).collect();
        rendered.push((row, cells?));
    }
    Ok(html! {
        table class=(TABLE_CLASS) {
            thead {
                tr {
                    @if let Some(picks) = picks {
                        th scope="col" class="autumn-view-pick" {
                            input type="checkbox" class="autumn-view-pick-all"
                                aria-label=(picks.all) checked[all_picked(rows)];
                        }
                    }
                    @for column in columns { (column_header(column)) }
                }
            }
            tbody {
                @if rows.is_empty() {
                    tr {
                        td colspan=(columns.len() + usize::from(picks.is_some())) {
                            span role="status" { (empty) }
                        }
                    }
                }
                @for (row, cells) in &rendered {
                    tr {
                        @if let Some(picks) = picks {
                            td class="autumn-view-pick" {
                                @if let Some(pick) = &row.pick {
                                    input type="checkbox" name={ (PICK_PREFIX) (picks.name) }
                                        value=(row.key) aria-label=(pick.label)
                                        checked[pick.picked];
                                }
                            }
                        }
                        @for cell in cells { td { (cell) } }
                    }
                }
            }
        }
    })
}

/// A column header: its label, or the link that sorts by it and the order the
/// rows have now.
fn column_header(column: &Column) -> Html {
    let Some(Sort { href, order }) = &column.sort else {
        return html! { th scope="col" { (column.label) } };
    };
    let (state, mark) = match order {
        None => ("none", None),
        Some(Order::Ascending) => ("ascending", Some(" ▲")),
        Some(Order::Descending) => ("descending", Some(" ▼")),
    };
    html! {
        th scope="col" aria-sort=(state) {
            a href=(href) {
                (column.label)
                @if let Some(mark) = mark { span aria-hidden="true" { (mark) } }
            }
        }
    }
}

/// One table cell. Text sits in the cell itself, not in a paragraph.
fn cell<'a>(view: &'a View, context: Context<'a>) -> Result<Html, ViewError> {
    match view {
        View::Text { text, tone } => Ok(tone_class(*tone).map_or_else(
            || html! { (text) },
            |tone| html! { span class=(tone) { (text) } },
        )),
        other => node(other, context),
    }
}

/// The button that sends the form around it.
fn submit_button(label: &str, variant: Variant, disabled: bool) -> Html {
    let config = ButtonConfig::new()
        .variant(button_variant(variant))
        .submit();
    if disabled {
        button(label, &config.disabled())
    } else {
        button(label, &config)
    }
}

fn nodes<'a>(views: &'a [View], context: Context<'a>) -> Result<Html, ViewError> {
    let mut out = String::new();
    for view in views {
        out.push_str(&node(view, context)?.into_string());
    }
    Ok(Html::from_already_escaped(out))
}

/// An input, a select or a checkbox.
fn control<'a>(view: &'a View, context: Context<'a>) -> Result<Html, ViewError> {
    Ok(match view {
        View::Input {
            name,
            label,
            format,
            value,
            hint,
            required,
            error,
        } => {
            let mut parts = Field::new(name, label, hint.as_deref(), error.as_deref(), context)?;
            parts.required = *required;
            field(&parts, &text_input(&parts, *format, value))
        }
        View::Select {
            name,
            label,
            options,
            value,
            required,
            error,
        } => {
            let mut parts = Field::new(name, label, None, error.as_deref(), context)?;
            parts.required = *required;
            field(&parts, &select(&parts, options, value))
        }
        View::Checkbox {
            name,
            label,
            checked,
        } => checkbox(&Field::new(name, label, None, None, context)?, *checked),
        _ => Html::default(),
    })
}

/// What the markup of every control in a form needs.
struct Field<'a> {
    /// The control's id.
    id: String,
    /// The form field it sends.
    name: String,
    label: &'a str,
    hint: Option<&'a str>,
    error: Option<&'a str>,
    /// Whether the browser stops a submit while it is empty.
    required: bool,
    /// Whether it takes the focus when it is swapped in.
    focus: bool,
}

impl<'a> Field<'a> {
    fn new(
        name: &'a Key,
        label: &'a str,
        hint: Option<&'a str>,
        error: Option<&'a str>,
        context: Context<'a>,
    ) -> Result<Self, ViewError> {
        let form = context
            .form
            .ok_or_else(|| ViewError::OutsideForm(label.to_owned()))?;
        Ok(Self {
            // Neither key holds `_`, so each id is unique for the pair, and
            // an error never has the id of another input.
            id: format!("view-input-{form}_{name}"),
            name: format!("{FIELD_PREFIX}{name}"),
            label,
            hint,
            error,
            required: false,
            focus: context.focus == Some((form, name)),
        })
    }

    fn error_id(&self) -> String {
        format!("{}_error", self.id)
    }

    fn hint_id(&self) -> String {
        format!("{}_hint", self.id)
    }

    const fn class(&self) -> &'static str {
        if self.error.is_some() {
            "autumn-field__input autumn-field__input--invalid"
        } else {
            "autumn-field__input"
        }
    }

    fn aria_required(&self) -> Option<&'static str> {
        self.required.then_some("true")
    }

    fn invalid(&self) -> Option<&'static str> {
        self.error.map(|_| "true")
    }

    /// The ids of the error and the hint, for `aria-describedby`.
    fn described_by(&self) -> Option<String> {
        let ids: Vec<String> = [
            self.error.map(|_| self.error_id()),
            self.hint.map(|_| self.hint_id()),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!ids.is_empty()).then(|| ids.join(" "))
    }
}

/// A control with its label, error and hint, in the classes and with the ARIA
/// attributes of autumn-web's form fields.
///
/// The error and the hint sit above the control, so the control stays level
/// with a button beside it.
fn field(parts: &Field<'_>, control: &Html) -> Html {
    html! {
        div class="autumn-field" {
            label for=(parts.id) class="autumn-field__label" {
                (parts.label)
                @if parts.required {
                    span class="autumn-field__required" aria-hidden="true" { "*" }
                }
            }
            @if let Some(error) = parts.error {
                div id=(parts.error_id()) role="alert" class="autumn-field__errors" {
                    p class="autumn-field__error" { (error) }
                }
            }
            @if let Some(hint) = parts.hint {
                p id=(parts.hint_id()) class="autumn-field__hint" { (hint) }
            }
            (control)
        }
    }
}

/// The control of an input. A password's value stays out of the page.
fn text_input(parts: &Field<'_>, format: Format, value: &str) -> Html {
    let (kind, step) = match format {
        Format::Area | Format::Code => {
            let code = format == Format::Code;
            let class = if code {
                format!("{} autumn-view-code", parts.class())
            } else {
                parts.class().to_owned()
            };
            // A parser drops the first line break of a text area, so one more
            // keeps a value that starts with one.
            return html! {
                textarea id=(parts.id) name=(parts.name) rows="5" maxlength=(format.max_len())
                    class=(class) spellcheck=[code.then_some("false")]
                    required[parts.required] aria-required=[parts.aria_required()]
                    autofocus[parts.focus] aria-invalid=[parts.invalid()]
                    aria-describedby=[parts.described_by()] { "\n" (value) }
            };
        }
        Format::Line => ("text", None),
        Format::Password => ("password", None),
        Format::Integer => ("number", Some("1")),
        Format::Decimal => ("number", Some("any")),
        Format::Date => ("date", None),
        Format::DateTime => ("datetime-local", None),
    };
    let secret = format == Format::Password;
    let value = if secret { "" } else { value };
    // `maxlength` counts only for the types that hold free text.
    let max = matches!(format, Format::Line | Format::Password).then(|| format.max_len());
    html! {
        input type=(kind) id=(parts.id) name=(parts.name) value=(value) step=[step]
            maxlength=[max] autocomplete=[secret.then_some("new-password")]
            class=(parts.class()) required[parts.required]
            aria-required=[parts.aria_required()] autofocus[parts.focus]
            aria-invalid=[parts.invalid()] aria-describedby=[parts.described_by()];
    }
}

fn select(parts: &Field<'_>, options: &[Choice], value: &str) -> Html {
    html! {
        select id=(parts.id) name=(parts.name) class=(parts.class())
            required[parts.required] aria-required=[parts.aria_required()] autofocus[parts.focus]
            aria-invalid=[parts.invalid()] aria-describedby=[parts.described_by()] {
            @for option in options {
                option value=(option.value) selected[option.value == value] { (option.label) }
            }
        }
    }
}

/// A checkbox with its label after it.
fn checkbox(parts: &Field<'_>, checked: bool) -> Html {
    html! {
        div class="autumn-field autumn-field--checkbox" {
            input type="checkbox" id=(parts.id) name=(parts.name) value=(CHECKED)
                class=(parts.class()) checked[checked] autofocus[parts.focus];
            label for=(parts.id) class="autumn-field__label" { (parts.label) }
        }
    }
}

/// A button through autumn-ui's widget. An enabled one posts its action; a
/// disabled one posts nothing, so it carries no htmx attributes.
///
/// htmx adds the inputs of the form around a button to what the button posts,
/// and lets it inherit the form's `hx-vals`. Inside a form, `hx-params` keeps
/// the post to the button's own action.
fn action_button(
    label: &str,
    about: Option<&str>,
    variant: Variant,
    action: &ActionRef,
    disabled: bool,
    context: Context<'_>,
) -> Html {
    let config = ButtonConfig::new().variant(button_variant(variant));
    let name = accessible_name(label, about);
    let mut attrs = Vec::new();
    if about.is_some() {
        attrs.push(("aria-label", name.as_str()));
    }
    if disabled {
        return button(label, &config.attrs(&attrs).disabled());
    }
    let vals = hx_vals(action);
    attrs.extend([
        ("hx-post", context.opts.action_path),
        ("hx-swap", SWAP),
        ("hx-vals", vals.as_str()),
    ]);
    let params;
    if context.form.is_some() {
        params = hx_params(action);
        attrs.push(("hx-params", &params));
    }
    button(label, &config.attrs(&attrs))
}

/// The names of the form fields [`hx_vals`] sends, as `hx-params` lists them.
fn hx_params(action: &ActionRef) -> String {
    let mut out = String::from(ACTION_FIELD);
    for (field, _) in action.fields() {
        out.push(',');
        out.push_str(FIELD_PREFIX);
        out.push_str(field);
    }
    out
}

/// The action as the JSON object htmx sends as form fields.
fn hx_vals(action: &ActionRef) -> String {
    let mut out = String::from("{");
    push_json_string(&mut out, ACTION_FIELD);
    out.push(':');
    push_json_string(&mut out, action.name());
    for (field, value) in action.fields() {
        out.push(',');
        push_json_string(&mut out, &format!("{FIELD_PREFIX}{field}"));
        out.push(':');
        push_json_string(&mut out, value);
    }
    out.push('}');
    out
}

/// Write `text` as a JSON string literal: quoted, with `"`, `\` and control
/// characters escaped. Other characters, non-ASCII ones too, pass through.
fn push_json_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let code = u32::from(c);
                out.push_str("\\u00");
                out.push(hex_digit(code >> 4));
                out.push(hex_digit(code & 0xf));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// One lowercase hex digit for `nibble`, which is below 16.
fn hex_digit(nibble: u32) -> char {
    char::from_digit(nibble, 16).unwrap_or('0')
}

const fn button_variant(variant: Variant) -> ButtonVariant {
    match variant {
        Variant::Primary => ButtonVariant::Primary,
        Variant::Secondary => ButtonVariant::Secondary,
        Variant::Ghost => ButtonVariant::Ghost,
        Variant::Destructive => ButtonVariant::Destructive,
    }
}

/// The classes of a link that looks like a button: autumn-ui's `button` lets
/// an `<a>` use them.
const fn link_class(variant: Variant) -> &'static str {
    match variant {
        Variant::Primary => "autumn-button autumn-button--primary autumn-button--md",
        Variant::Secondary => "autumn-button autumn-button--secondary autumn-button--md",
        Variant::Ghost => "autumn-button autumn-button--ghost autumn-button--md",
        Variant::Destructive => "autumn-button autumn-button--destructive autumn-button--md",
    }
}

fn gap_class(gap: Space) -> String {
    format!("autumn-view-gap-{}", gap.name())
}

fn region_id(key: &Key) -> String {
    format!("view-region-{key}")
}

/// A key holds `a-z`, `0-9` and `-` only, so `_` cannot occur in either part
/// and the id of one item never equals the id of another.
fn item_id(list: &Key, item: &Key) -> String {
    format!("view-item-{list}_{item}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{
        button as view_button, card as view_card, empty, form, heading, input, item, link, list,
        muted, region, row, stack, submit, text,
    };

    fn k(s: &str) -> Key {
        Key::new(s).expect("test key")
    }

    fn act(name: &str) -> ActionRef {
        ActionRef::new(name).expect("test action")
    }

    fn render_str(view: &View) -> String {
        render(view, &HtmlOptions::default())
            .expect("renders")
            .into_string()
    }

    /// The value of the first `name="…"` attribute, with the four entities
    /// autumn-ui and maud write turned back into characters.
    fn attr(html: &str, name: &str) -> String {
        let start = html
            .find(&format!(" {name}=\""))
            .unwrap_or_else(|| panic!("no {name} in {html}"))
            + name.len()
            + 3;
        let end = start + html[start..].find('"').expect("closing quote");
        html[start..end]
            .replace("&quot;", "\"")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    }

    /// A JSON object whose values are strings, as `hx_vals` writes it. It
    /// reads the escapes JSON allows, so a round trip proves the writer.
    fn parse_object(json: &str) -> Vec<(String, String)> {
        let mut chars = json.chars().peekable();
        let mut pairs = Vec::new();
        assert_eq!(chars.next(), Some('{'));
        loop {
            match chars.next() {
                Some('}') => break,
                Some(',') => continue,
                Some('"') => {}
                other => panic!("unexpected {other:?} in {json}"),
            }
            let key = parse_string(&mut chars);
            assert_eq!(chars.next(), Some(':'));
            assert_eq!(chars.next(), Some('"'));
            let value = parse_string(&mut chars);
            pairs.push((key, value));
        }
        assert_eq!(chars.next(), None, "trailing input in {json}");
        pairs
    }

    fn parse_string(chars: &mut impl Iterator<Item = char>) -> String {
        let mut out = String::new();
        loop {
            match chars.next().expect("unterminated string") {
                '"' => return out,
                '\\' => match chars.next().expect("escape") {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let hex: String = chars.take(4).collect();
                        let code = u32::from_str_radix(&hex, 16).expect("hex escape");
                        out.push(char::from_u32(code).expect("scalar value"));
                    }
                    c => out.push(c),
                },
                c => {
                    assert!(u32::from(c) >= 0x20, "raw control character {c:?}");
                    out.push(c);
                }
            }
        }
    }

    /// A form with a fixed field, an input that has an error, a button that is
    /// not the submit button, and the submit button.
    fn new_task(error: &str) -> View {
        form(
            k("new"),
            act("task.add").with("list", "7").expect("valid"),
            row(
                Space::Sm,
                [
                    input(k("title"), "New <task>")
                        .value("a \"b\"")
                        .error(error)
                        .into(),
                    view_button("Fill in", act("fill").with("from", "last").expect("valid")).into(),
                    submit("Add").variant(Variant::Secondary).into(),
                ],
            ),
        )
    }

    fn every_variant() -> View {
        stack(
            Space::Lg,
            [
                heading(Level::H1, "Title"),
                heading(Level::H2, "Section"),
                heading(Level::H3, "Sub"),
                region(k("summary"), muted("2 open")),
                view_card()
                    .title("Today")
                    .child(list(
                        k("tasks"),
                        [item(
                            k("1"),
                            row(
                                Space::Sm,
                                [text("Write"), view_button("Go", act("go")).into()],
                            ),
                        )],
                    ))
                    .footer(link("All", "/all"))
                    .into(),
                new_task("Too short"),
                empty("Nothing", "Add one."),
                View::Raw {
                    html: "<b>raw</b>".into(),
                },
            ],
        )
    }

    /// The widgets below are drawn by hand and through a [`View`]. Both must
    /// give the same bytes, so a page can move to a `View` and not change.
    fn html(view: &View) -> String {
        render(view, &HtmlOptions::default())
            .expect("renders")
            .into_string()
    }

    #[test]
    fn an_error_never_takes_the_id_of_another_input() {
        let key = |name: &str| Key::new(name).expect("key");
        let view = crate::form(
            key("f"),
            ActionRef::new("go").expect("name"),
            crate::stack(
                Space::Sm,
                [
                    crate::input(key("title"), "Title")
                        .error("Too short")
                        .into(),
                    crate::input(key("title-error"), "Other").into(),
                    crate::submit("Go").into(),
                ],
            ),
        );
        let out = html(&view);
        let ids: Vec<&str> = out
            .split(" id=\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .collect();
        let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
        assert_eq!(ids.len(), 4, "{ids:?}");
        assert_eq!(unique.len(), ids.len(), "{ids:?}");
        assert!(out.contains(r#"aria-describedby="view-input-f_title_error""#));
    }

    #[test]
    fn details_are_the_collapsible_widget_byte_for_byte() {
        let view = crate::details(
            Key::new("why").expect("key"),
            "refused <1>",
            crate::text("no relay"),
        );
        let config = CollapsibleConfig::new()
            .class("autumn-view-details")
            .attrs(&[("id", "view-details-why")]);
        let body = html! { p class="autumn-view-text" { "no relay" } };
        assert_eq!(
            html(&view),
            collapsible_with("refused <1>", &body, &config).into_string()
        );
    }

    #[test]
    fn a_refresh_posts_its_action_on_a_timer_one_at_a_time() {
        let action = ActionRef::new("job.counters").expect("name");
        assert_eq!(
            html(&crate::refresh(2, action)),
            "<span class=\"autumn-view-refresh\" hidden hx-post=\"/_view/action\" \
             hx-trigger=\"every 2s\" hx-sync=\"this:drop\" hx-swap=\"none settle:0ms\" \
             hx-vals=\"{&quot;_action&quot;:&quot;job.counters&quot;}\"></span>"
        );
    }

    #[test]
    fn each_tone_has_a_class_the_stylesheet_styles() {
        for (tone, class) in [
            (crate::strong("x"), "autumn-view-strong"),
            (crate::warning("x"), "autumn-view-warning"),
            (crate::muted("x"), "autumn-view-muted"),
        ] {
            assert!(html(&tone).contains(&format!("autumn-view-text {class}")));
            assert!(VIEW_CSS.contains(&format!(".{class}")), "{class}");
            let table = crate::table(
                Key::new("t").expect("key"),
                ["A"],
                [crate::table_row(Key::new("1").expect("key"), [tone])],
                "None",
            );
            assert!(html(&table).contains(&format!("<span class=\"{class}\">x</span>")));
        }
    }

    #[test]
    fn a_card_note_and_what_a_button_acts_on_reach_the_page() {
        let retry = |disabled| {
            crate::button("Retry", ActionRef::new("retry").expect("name"))
                .about("send_mail")
                .disabled(disabled)
        };
        let view = crate::card()
            .title("Failed")
            .note("7 total")
            .child(retry(false))
            .child(retry(true))
            .into();
        let out = html(&view);
        assert!(out.contains("</h2><span class=\"autumn-view-note\">7 total</span></div>"));
        assert_eq!(out.matches("aria-label=\"Retry: send_mail\"").count(), 2);
        assert_eq!(out.matches("hx-post").count(), 1, "{out}");
    }

    #[test]
    fn a_stat_is_the_stat_card_widget_byte_for_byte() {
        let view = crate::stat("Failed <7d>", "1024");
        assert_eq!(
            render(&view, &HtmlOptions::default())
                .expect("renders")
                .into_string(),
            stat_card("Failed <7d>", "1024", None).into_string()
        );
    }

    #[test]
    fn a_table_is_the_data_table_widget_byte_for_byte() {
        use autumn_ui::widgets::{DataTableConfig, data_table};

        struct Job {
            name: &'static str,
            started: Option<&'static str>,
        }
        let jobs = [
            Job {
                name: "send <mail>",
                started: Some("12:00"),
            },
            Job {
                name: "sweep",
                started: None,
            },
        ];
        let columns: Vec<autumn_ui::widgets::Column<'_, Job>> = vec![
            autumn_ui::widgets::Column::new("Job", |job: &Job| html! { (job.name) }),
            autumn_ui::widgets::Column::new("Started", |job: &Job| {
                job.started.map_or_else(
                    || html! { span class="autumn-view-muted" { "-" } },
                    |at| html! { (at) },
                )
            }),
        ];
        let config = DataTableConfig::new("No jobs.").class(TABLE_CLASS);

        for jobs in [&jobs[..], &[]] {
            let view = crate::table(
                Key::new("jobs").expect("key"),
                ["Job", "Started"],
                jobs.iter().enumerate().map(|(i, job)| {
                    crate::table_row(
                        Key::new(i.to_string()).expect("key"),
                        [
                            crate::text(job.name),
                            job.started.map_or_else(|| crate::muted("-"), crate::text),
                        ],
                    )
                }),
                "No jobs.",
            );
            assert_eq!(
                render(&view, &HtmlOptions::default())
                    .expect("renders")
                    .into_string(),
                data_table(jobs, &columns, &config).into_string()
            );
        }
    }

    #[test]
    fn every_variant_renders() {
        let html = render_str(&every_variant());
        for needle in [
            r#"<div class="autumn-view-stack autumn-view-gap-lg">"#,
            r#"<h1 class="autumn-view-heading">Title</h1>"#,
            r#"<h2 class="autumn-view-heading">Section</h2>"#,
            r#"<h3 class="autumn-view-heading">Sub</h3>"#,
            r#"<div id="view-region-summary" class="autumn-view-region">"#,
            r#"<p class="autumn-view-text autumn-view-muted">2 open</p>"#,
            r#"class="autumn-card""#,
            r#"<h2 class="autumn-card__title">Today</h2>"#,
            r#"<ul id="view-list-tasks" class="autumn-view-list">"#,
            r#"<li id="view-item-tasks_1" class="autumn-view-item">"#,
            r#"<div class="autumn-view-row autumn-view-gap-sm">"#,
            r#"<p class="autumn-view-text">Write</p>"#,
            "autumn-button--primary",
            r#"<div class="autumn-card__footer">"#,
            r#"<a class="autumn-view-link" href="/all">All</a>"#,
            r#"class="autumn-empty-state""#,
            "<b>raw</b>",
        ] {
            assert!(html.contains(needle), "missing {needle} in {html}");
        }
    }

    #[test]
    fn the_markup_has_no_inline_style() {
        let html = render_str(&every_variant());
        assert!(!html.contains("style="), "{html}");
        assert!(!html.contains("<style"), "{html}");
    }

    #[test]
    fn text_labels_and_titles_are_escaped() {
        let view = stack(
            Space::Md,
            [
                text("<script>alert(1)</script>"),
                view_button("<script>x</script>", act("go")).into(),
                view_card().title("<script>t</script>").into(),
                heading(Level::H1, "<script>h</script>"),
                link("<script>l</script>", "/a?b=\"c\""),
                empty("<script>e</script>", "<script>b</script>"),
            ],
        );
        let html = render_str(&view);
        assert!(!html.contains("<script"), "{html}");
        assert!(
            html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "{html}"
        );
        assert!(html.contains(r#"href="/a?b=&quot;c&quot;""#), "{html}");
    }

    #[test]
    fn hx_vals_round_trip_quotes_backslashes_newlines_and_non_ascii() {
        let tricky = "say \"hi\"\\ now\nthen\ttab\r\u{1}ünïcødé ✓ </button>";
        let action = act("task.rename")
            .with("id", "7")
            .and_then(|a| a.with("title", tricky))
            .expect("valid action");
        let html = render_str(&view_button("Rename", action.clone()).into());
        let vals = attr(&html, "hx-vals");
        assert_eq!(
            vals,
            "{\"_action\":\"task.rename\",\"f.id\":\"7\",\"f.title\":\"say \\\"hi\\\"\\\\ now\\nthen\\ttab\\r\\u0001ünïcødé ✓ </button>\"}"
        );
        let pairs = parse_object(&vals);
        assert_eq!(action_from_form(pairs), Ok(action));
    }

    #[test]
    fn the_default_options_post_to_the_default_action_path() {
        assert_eq!(
            HtmlOptions::default().action_path,
            crate::DEFAULT_ACTION_PATH
        );
    }

    #[test]
    fn a_button_posts_to_the_action_path_and_swaps_nothing() {
        let opts = HtmlOptions {
            action_path: "/app/act",
        };
        let html = render(&view_button("Go", act("go")).into(), &opts)
            .expect("renders")
            .into_string();
        assert_eq!(attr(&html, "hx-post"), "/app/act");
        assert_eq!(attr(&html, "hx-swap"), SWAP);
        assert_eq!(attr(&html, "hx-vals"), r#"{"_action":"go"}"#);
    }

    #[test]
    fn a_disabled_button_is_disabled_and_posts_nothing() {
        let html = render_str(&view_button("Clear", act("clear")).disabled(true).into());
        assert!(html.contains(" disabled"), "{html}");
        assert!(!html.contains("hx-post"), "{html}");
        assert!(!html.contains("hx-vals"), "{html}");
    }

    #[test]
    fn a_card_renders_as_autumn_ui_renders_it() {
        let view: View = view_card()
            .title("Today")
            .child(text("body"))
            .footer(link("All", "/all"))
            .into();
        let body = html! { p class="autumn-view-text" { "body" } };
        let footer = html! {
            div class="autumn-view-row autumn-view-gap-sm" {
                a class="autumn-view-link" href="/all" { "All" }
            }
        };
        let direct = card(&body, &CardConfig::new().title("Today").footer(footer));
        assert_eq!(render_str(&view), direct.into_string());

        let bare: View = view_card().child(text("body")).into();
        let direct = card(&body, &CardConfig::new());
        assert_eq!(render_str(&bare), direct.into_string());
    }

    #[test]
    fn a_button_renders_as_autumn_ui_renders_it() {
        let action = act("task.delete").with("id", "3").expect("valid");
        let view: View = view_button("Delete", action)
            .variant(Variant::Destructive)
            .into();
        let config = ButtonConfig::new()
            .variant(ButtonVariant::Destructive)
            .attrs(&[
                ("hx-post", "/_view/action"),
                ("hx-swap", SWAP),
                ("hx-vals", r#"{"_action":"task.delete","f.id":"3"}"#),
            ]);
        assert_eq!(render_str(&view), button("Delete", &config).into_string());

        let disabled: View = view_button("Clear", act("clear"))
            .variant(Variant::Secondary)
            .disabled(true)
            .into();
        let config = ButtonConfig::new()
            .variant(ButtonVariant::Secondary)
            .disabled();
        assert_eq!(
            render_str(&disabled),
            button("Clear", &config).into_string()
        );
    }

    #[test]
    fn every_variant_maps_to_its_autumn_ui_variant() {
        for (variant, class) in [
            (Variant::Primary, "autumn-button--primary"),
            (Variant::Secondary, "autumn-button--secondary"),
            (Variant::Ghost, "autumn-button--ghost"),
            (Variant::Destructive, "autumn-button--destructive"),
        ] {
            let html = render_str(&view_button("Go", act("go")).variant(variant).into());
            assert!(html.contains(class), "{variant:?}: {html}");
        }
    }

    #[test]
    fn render_checks_the_tree_first() {
        let twice = stack(
            Space::Md,
            [region(k("a"), text("1")), region(k("a"), text("2"))],
        );
        assert_eq!(
            render(&twice, &HtmlOptions::default()).map(Html::into_string),
            Err(ViewError::DuplicateRegion(k("a")))
        );
        assert_eq!(
            render(&empty(" ", "body"), &HtmlOptions::default()).map(Html::into_string),
            Err(ViewError::Unlabelled)
        );
    }

    #[test]
    fn item_ids_are_unique_across_lists_whose_keys_share_dashes() {
        let view = stack(
            Space::Md,
            [
                list(k("a-b"), [item(k("c"), text("1"))]),
                list(k("a"), [item(k("b-c"), text("2"))]),
            ],
        );
        let html = render_str(&view);
        assert!(html.contains(r#"id="view-item-a-b_c""#), "{html}");
        assert!(html.contains(r#"id="view-item-a_b-c""#), "{html}");
    }

    #[test]
    fn outcome_fragments_swap_each_region_out_of_band() {
        let outcome = ActionOutcome::new()
            .replace(k("summary"), muted("1 open"))
            .replace(k("task-list"), empty("No tasks", "Add one."));
        let html = outcome_fragments(&outcome, &HtmlOptions::default())
            .expect("renders")
            .into_string();
        let page = render_str(&region(k("summary"), muted("2 open")));
        let page_open = &page[..=page.find('>').expect("tag")];
        assert!(
            html.starts_with(&page_open.replace('>', r#" hx-swap-oob="outerHTML">"#)),
            "{html}"
        );
        assert!(html.contains(
            r#"<div id="view-region-task-list" class="autumn-view-region" hx-swap-oob="outerHTML">"#
        ));
        assert_eq!(html.matches("hx-swap-oob").count(), 2, "{html}");
        assert!(
            html.contains("1 open") && html.contains("No tasks"),
            "{html}"
        );
    }

    #[test]
    fn outcome_fragments_check_each_view() {
        let outcome = ActionOutcome::new().replace(k("a"), view_button(" ", act("go")));
        assert_eq!(
            outcome_fragments(&outcome, &HtmlOptions::default()).map(Html::into_string),
            Err(ViewError::Unlabelled)
        );
        assert_eq!(
            outcome_fragments(&ActionOutcome::new(), &HtmlOptions::default())
                .map(Html::into_string),
            Ok(String::new())
        );
    }

    #[test]
    fn htmx_headers_map_the_first_navigate() {
        assert_eq!(htmx_headers(&ActionOutcome::new()), Ok(vec![]));
        let outcome = ActionOutcome::new()
            .effect(Effect::navigate("/done"))
            .effect(Effect::navigate("/later"));
        assert_eq!(
            htmx_headers(&outcome),
            Ok(vec![("HX-Location", "/done".to_owned())])
        );
    }

    #[test]
    fn a_foreign_or_unprintable_navigate_never_reaches_a_header() {
        for path in ["https://evil.test/", "/t\u{e2}ches"] {
            let outcome = ActionOutcome::new().effect(Effect::navigate(path));
            assert_eq!(
                htmx_headers(&outcome),
                Err(ViewError::BadNavigate(path.to_owned()))
            );
            assert_eq!(
                outcome_fragments(&outcome, &HtmlOptions::default()).map(Html::into_string),
                Err(ViewError::BadNavigate(path.to_owned()))
            );
        }
    }

    #[test]
    fn zero_width_labels_are_refused_not_panicked_on() {
        for blank in ["\u{200B}", "\u{FEFF}", "\u{2060}"] {
            let opts = HtmlOptions::default();
            assert_eq!(
                render(&view_button(blank, act("go")).into(), &opts).map(Html::into_string),
                Err(ViewError::Unlabelled)
            );
            assert_eq!(
                render(&empty(blank, "body"), &opts).map(Html::into_string),
                Err(ViewError::Unlabelled)
            );
            let outcome = ActionOutcome::new().replace(k("a"), view_button(blank, act("go")));
            assert_eq!(
                outcome_fragments(&outcome, &opts).map(Html::into_string),
                Err(ViewError::Unlabelled)
            );
        }
    }

    #[test]
    fn the_core_blank_rule_matches_autumn_ui() {
        for text in [
            "",
            " ",
            "\u{200B}",
            "\u{200C}\u{200D}",
            "\u{2060}",
            "\u{FEFF}",
            "a",
            "a\u{200B}",
            "\u{00A0}",
        ] {
            assert_eq!(
                crate::view::is_blank(text),
                autumn_ui::a11y::is_blank(text),
                "{text:?}"
            );
        }
    }

    #[test]
    fn action_from_form_reads_name_and_fields_and_ignores_the_rest() {
        let pairs = [
            ("_csrf", "token"),
            ("_action", "task.toggle"),
            ("f.id", "4"),
            ("title", "ignored"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let expected = act("task.toggle").with("id", "4").expect("valid");
        assert_eq!(action_from_form(pairs), Ok(expected));
    }

    #[test]
    fn action_from_form_refuses_missing_repeated_and_invalid() {
        let pairs = |list: &[(&str, &str)]| {
            list.iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            action_from_form(pairs(&[("f.id", "1")])),
            Err(FormError::MissingAction)
        );
        assert_eq!(
            action_from_form(pairs(&[("_action", "a"), ("_action", "b")])),
            Err(FormError::Repeated("_action".into()))
        );
        assert_eq!(
            action_from_form(pairs(&[("_action", "a"), ("f.id", "1"), ("f.id", "2")])),
            Err(FormError::Repeated("f.id".into()))
        );
        assert_eq!(
            action_from_form(pairs(&[("_action", "DROP TABLE")])),
            Err(FormError::Invalid(KeyError::BadByte(0)))
        );
        assert_eq!(
            action_from_form(pairs(&[("_action", "a"), ("f.Bad", "1")])),
            Err(FormError::Invalid(KeyError::BadByte(0)))
        );
        assert!(matches!(
            action_from_form(pairs(&[("_action", "a"), ("f.", "1")])),
            Err(FormError::Invalid(KeyError::Empty))
        ));
    }

    #[test]
    fn view_css_has_a_gap_class_per_space_using_its_token() {
        for space in Space::ALL {
            let rule = space.css_var().map_or_else(
                || format!(".autumn-view-gap-{}{{gap:0}}", space.name()),
                |var| format!(".autumn-view-gap-{}{{gap:var({var})}}", space.name()),
            );
            assert!(VIEW_CSS.contains(&rule), "missing {rule}");
        }
        assert!(VIEW_CSS.contains(".autumn-view-muted{color:var(--text-muted)}"));
    }

    #[test]
    fn every_var_in_view_css_is_declared_in_tokens_css() {
        let tokens = include_str!("../../autumn-ui/src/tokens.css");
        for part in VIEW_CSS.split("var(").skip(1) {
            let name = &part[..part.find(')').expect("closing paren")];
            assert!(
                tokens.contains(&format!("{name}:")),
                "{name} is not in tokens.css"
            );
        }
    }

    #[test]
    fn every_class_the_renderer_writes_has_a_rule_or_is_a_hook() {
        // Regions, items and links need no layout of their own; they are
        // hooks for an app's stylesheet.
        let hooks = ["autumn-view-region", "autumn-view-item", "autumn-view-link"];
        let html = render_str(&every_variant());
        for class in html
            .split("class=\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .flat_map(str::split_whitespace)
            .filter(|class| class.starts_with("autumn-view-"))
        {
            assert!(
                hooks.contains(&class) || VIEW_CSS.contains(&format!(".{class}")),
                "{class} has no rule in VIEW_CSS"
            );
        }
    }

    #[test]
    fn a_form_posts_its_action_and_names_its_inputs_as_fields() {
        let html = render_str(&new_task("Too <short>"));
        let tag = &html[..=html.find('>').expect("tag")];
        assert!(tag.starts_with(r#"<form id="view-form-new""#), "{tag}");
        assert_eq!(attr(tag, "method"), "post");
        assert_eq!(attr(tag, "hx-post"), "/_view/action");
        assert_eq!(attr(tag, "hx-swap"), SWAP);
        assert_eq!(
            attr(tag, "hx-vals"),
            r#"{"_action":"task.add","f.list":"7"}"#
        );
        for needle in [
            r#"<label for="view-input-new_title" class="autumn-field__label">New &lt;task&gt;</label>"#,
            r#"<div id="view-input-new_title_error" role="alert" class="autumn-field__errors"><p class="autumn-field__error">Too &lt;short&gt;</p></div>"#,
            r#"<input type="text" id="view-input-new_title" name="f.title" value="a &quot;b&quot;" maxlength="1365" class="autumn-field__input autumn-field__input--invalid" aria-invalid="true" aria-describedby="view-input-new_title_error">"#,
            r#"<button type="submit" class="autumn-button autumn-button--secondary"#,
        ] {
            assert!(html.contains(needle), "missing {needle} in {html}");
        }

        // What a browser posts decodes to what the core builds.
        let mut pairs = parse_object(&attr(tag, "hx-vals"));
        pairs.push(("f.title".into(), "a \"b\"".into()));
        assert_eq!(
            Some(action_from_form(pairs).expect("decodes")),
            new_task("x").submission().map(|a| a.expect("encodes"))
        );
    }

    #[test]
    fn an_input_with_no_error_is_not_marked_invalid() {
        let html = render_str(&form(
            k("f"),
            act("go"),
            stack(
                Space::Sm,
                [
                    input(k("a"), "A").into(),
                    submit("Go").disabled(true).into(),
                ],
            ),
        ));
        for absent in ["aria-", "invalid", "role=", "autofocus"] {
            assert!(!html.contains(absent), "{absent} in {html}");
        }
        assert!(html.contains(r#"<button type="submit""#), "{html}");
        assert!(html.contains(" disabled"), "{html}");
    }

    #[test]
    fn a_button_in_a_form_posts_only_its_own_action() {
        let html = render_str(&new_task("x"));
        let at = html.find(r#"<button type="button""#).expect("the button");
        assert_eq!(attr(&html[at..], "hx-params"), "_action,f.from");
        // Outside a form there is nothing to keep out.
        assert!(!render_str(&view_button("Go", act("go")).into()).contains("hx-params"));
    }

    #[test]
    fn a_focus_effect_puts_autofocus_on_its_input_only() {
        let outcome = ActionOutcome::new()
            .replace(k("r"), new_task("x"))
            .effect(Effect::Focus {
                form: k("new"),
                input: k("title"),
            });
        assert_eq!(htmx_headers(&outcome), Ok(vec![]));
        let html = outcome_fragments(&outcome, &HtmlOptions::default())
            .expect("renders")
            .into_string();
        assert_eq!(html.matches(" autofocus").count(), 1, "{html}");
        let at = html.find("<input").expect("the input");
        assert!(
            html[at..]
                .split('>')
                .next()
                .is_some_and(|tag| tag.contains(" autofocus"))
        );
    }

    #[test]
    fn a_pending_load_posts_the_rest_from_the_last_region() {
        let resume = act("report.build").with("id", "3").expect("valid");
        let outcome = ActionOutcome::new()
            .replace(k("a"), text("1"))
            .replace(k("b"), text("Building…"))
            .load(resume.clone());
        let html = outcome_fragments(
            &outcome,
            &HtmlOptions {
                action_path: "/act",
            },
        )
        .expect("renders")
        .into_string();
        assert_eq!(html.matches("autumn-view-pending").count(), 1, "{html}");
        let at = html
            .find("<span class=\"autumn-view-pending\"")
            .expect("the trigger");
        assert!(at > html.find("view-region-b").expect("the last region"));
        let tag = &html[at..];
        assert!(tag.contains(" hidden"), "{tag}");
        assert_eq!(attr(tag, "hx-post"), "/act");
        assert_eq!(attr(tag, "hx-trigger"), "load");
        assert_eq!(attr(tag, "hx-swap"), SWAP);
        assert_eq!(
            action_from_form(parse_object(&attr(tag, "hx-vals"))),
            Ok(resume)
        );
    }
}
