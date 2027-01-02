//! Maud templates for the admin panel.
//!
//! All templates are server-rendered with HTMX for interactivity.
//! The design mirrors the actuator UI: system-ui font, Tailwind-ish
//! color palette, clean cards with subtle shadows.

use autumn_web::flash::{FLASH_CSS, FlashMessage, flash_messages};
use autumn_web::job::{
    JobAdminCounts, JobAdminPage, JobAdminRecord, JobAdminSnapshot, JobAdminStatus,
    JobScheduleSummary,
};
use autumn_web::pagination::Page;
use autumn_web::runtime_config::{ConfigChangeRecord, ConfigEntry};
use autumn_web::time::civil;
use autumn_web::ui::pagination::{PagerOptions, pagination_nav};
use autumn_web::widgets::{
    CardConfig, ConfirmActionConfig, ModalConfig, NavBarConfig, NavBarLayout, NavItem, card,
    confirm_action, modal, modal_close_button, nav_bar, stat_card,
};
use http::Method;
use maud::{DOCTYPE, Html, Output, ToHtml, html, html_lazy};
use serde_json::Value;
use std::borrow::Cow;

use crate::registry::{AdminRegistry, JOBS_NAV_SLUG, RUNTIME_CONFIG_NAV_SLUG};
use crate::traits::{
    AdminAction, AdminField, AdminFieldKind, AdminHistoryPage, AdminImportReport, CsvImportMode,
    ListResult, SortDirection, record_id,
};

use autumn_web::ui::tokens::TOKENS_CSS;

// ── CSS ─────────────────────────────────────────────────────────────

/// Admin-specific styles that build on the core design tokens
/// ([`TOKENS_CSS`], light and dark) and the framework's shared flash styles
/// ([`autumn_web::flash::FLASH_CSS`]).
const ADMIN_CSS: &str = "
    /* Skip-to-content link: visually hidden at rest, revealed on keyboard focus. */
    .admin-skip-link {
        position: absolute;
        top: -9999px;
        left: 0;
        z-index: 9999;
        padding: 0.5rem 1rem;
        background: var(--primary);
        color: var(--on-primary);
        border-radius: 0 0 0.25rem 0.25rem;
        font-size: 0.875rem;
        text-decoration: none;
    }
    .admin-skip-link:focus {
        top: 0;
        outline: 3px solid var(--primary);
        outline-offset: 2px;
    }
    * { box-sizing: border-box; margin: 0; padding: 0; }
    body {
        font-family: var(--font-family);
        background: var(--bg);
        color: var(--text);
        line-height: 1.5;
    }
    a { color: var(--primary); text-decoration: none; }
    a:hover { text-decoration: underline; }

    /* Layout */
    .admin-layout { display: flex; min-height: 100vh; }
    .admin-sidebar {
        width: 240px;
        background: var(--surface);
        border-right: 1px solid var(--border);
        padding: 1.5rem 0;
        position: fixed;
        top: 0;
        left: 0;
        bottom: 0;
        overflow-y: auto;
    }
    .admin-main {
        margin-left: 240px;
        flex: 1;
        padding: 2rem;
        min-width: 0;
    }
    .admin-sidebar .autumn-nav__brand {
        display: block;
        font-size: 1.125rem;
        font-weight: 700;
        padding: 0 1.5rem 1rem;
        border-bottom: 1px solid var(--border);
        margin-bottom: 1rem;
        color: var(--text);
    }
    .admin-sidebar .autumn-nav__items { list-style: none; }
    .admin-sidebar .autumn-nav__item a {
        display: block;
        padding: 0.5rem 1.5rem;
        color: var(--text-muted);
        font-size: 0.875rem;
        font-weight: 500;
        border-left: 3px solid transparent;
        transition: all 0.15s;
    }
    .admin-sidebar .autumn-nav__item a:hover {
        background: var(--bg);
        color: var(--text);
        text-decoration: none;
    }
    .admin-sidebar .autumn-nav__item a.active {
        background: var(--primary-light);
        color: var(--primary);
        border-left-color: var(--primary);
    }
    .admin-sidebar .autumn-nav__section {
        font-size: 0.7rem;
        text-transform: uppercase;
        letter-spacing: 0.05em;
        color: var(--text-muted);
        padding: 1rem 1.5rem 0.375rem;
        font-weight: 600;
    }
    /* The sidebar hides itself entirely below 768px (see the .admin-sidebar
       rule in the Responsive section) instead of collapsing behind nav_bar's
       own hamburger toggle, so the toggle stays hidden at every width. */
    .admin-sidebar .autumn-nav__toggle {
        display: none;
    }

    /* Cards */
    .autumn-card {
        background: var(--surface);
        border-radius: var(--radius);
        box-shadow: var(--shadow);
        margin-bottom: 1.5rem;
    }
    .autumn-card__header {
        display: flex;
        justify-content: space-between;
        align-items: center;
        padding: 1rem 1.5rem 0.75rem;
        border-bottom: 1px solid var(--border);
    }
    .header-actions form { display: inline; }
    .autumn-card__title {
        font-size: 1.125rem;
        font-weight: 600;
        margin: 0;
    }
    .autumn-card__body {
        padding: 1.5rem;
    }

    /* Buttons */
    .btn {
        display: inline-flex;
        align-items: center;
        gap: 0.375rem;
        padding: 0.5rem 1rem;
        border-radius: 0.375rem;
        font-size: 0.875rem;
        font-weight: 500;
        border: 1px solid var(--border);
        background: var(--surface);
        color: var(--text);
        cursor: pointer;
        transition: all 0.15s;
    }
    .btn:hover { background: var(--bg); text-decoration: none; }
    .btn-primary {
        background: var(--primary);
        color: var(--on-primary);
        border-color: var(--primary);
    }
    .btn-primary:hover { background: var(--primary-hover); }
    .btn-danger {
        background: var(--danger);
        color: var(--on-danger);
        border-color: var(--danger);
    }
    .btn-danger:hover { background: var(--danger-hover); }
    .btn-sm { padding: 0.25rem 0.625rem; font-size: 0.8125rem; }

    /* Tables */
    .table-wrap { overflow-x: auto; }
    table {
        width: 100%;
        border-collapse: collapse;
        font-size: 0.875rem;
    }
    th {
        text-align: left;
        padding: 0.75rem;
        font-weight: 600;
        color: var(--text-muted);
        font-size: 0.75rem;
        text-transform: uppercase;
        letter-spacing: 0.05em;
        border-bottom: 2px solid var(--border);
        white-space: nowrap;
        user-select: none;
    }
    th a { cursor: pointer; }
    th a:hover { color: var(--text); }
    th .sort-icon { font-size: 0.625rem; margin-left: 0.25rem; }
    td {
        padding: 0.75rem;
        border-bottom: 1px solid var(--border);
        max-width: 300px;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }
    tr:hover td { background: var(--bg); }
    .checkbox-cell { width: 40px; text-align: center; }

    /* Forms */
    .form-group { margin-bottom: 1rem; }
    .form-label {
        display: block;
        font-size: 0.875rem;
        font-weight: 500;
        margin-bottom: 0.375rem;
        color: var(--text);
    }
    .form-label .required { color: var(--danger); margin-left: 0.125rem; }
    .form-input {
        width: 100%;
        padding: 0.5rem 0.75rem;
        border: 1px solid var(--control-border);
        border-radius: 0.375rem;
        font-size: 0.875rem;
        line-height: 1.5;
        background: var(--surface);
        color: var(--text);
        transition: border-color 0.15s;
    }
    .form-input:focus {
        outline: 2px solid var(--primary);
        outline-offset: 2px;
        border-color: var(--primary);
        box-shadow: 0 0 0 3px var(--primary-light);
    }
    textarea.form-input { min-height: 100px; resize: vertical; }
    select.form-input { appearance: auto; }

    /* Action bar (bulk actions) */
    .action-bar {
        display: flex;
        gap: 0.5rem;
        align-items: center;
        margin-top: 0.75rem;
        padding-top: 0.75rem;
        border-top: 1px solid var(--border);
        font-size: 0.875rem;
        color: var(--text-muted);
    }

    /* Search bar */
    .search-bar {
        display: flex;
        gap: 0.75rem;
        margin-bottom: 1rem;
        align-items: center;
    }
    .search-bar input {
        flex: 1;
        padding: 0.5rem 0.75rem;
        border: 1px solid var(--control-border);
        border-radius: 0.375rem;
        font-size: 0.875rem;
    }
    .search-bar input:focus {
        outline: 2px solid var(--primary);
        outline-offset: 2px;
        border-color: var(--primary);
        box-shadow: 0 0 0 3px var(--primary-light);
    }

    /* Pagination */
    .pagination {
        display: flex;
        justify-content: space-between;
        align-items: center;
        margin-top: 1rem;
        font-size: 0.875rem;
        color: var(--text-muted);
    }
    .autumn-pager {
        display: flex;
        gap: 0.25rem;
    }
    .autumn-pager a, .autumn-pager span {
        padding: 0.375rem 0.75rem;
        border: 1px solid var(--border);
        border-radius: 0.375rem;
        font-size: 0.8125rem;
        color: var(--text);
    }
    .autumn-pager a:hover { background: var(--bg); text-decoration: none; }
    .autumn-pager .autumn-pager__current {
        background: var(--primary);
        color: var(--on-primary);
        border-color: var(--primary);
    }
    .autumn-pager .autumn-pager__ellipsis { border: none; color: var(--text-muted); }
    .autumn-pager .autumn-pager__disabled { color: var(--text-muted); opacity: 0.5; }

    /* Dashboard stats */
    .stats-grid {
        display: grid;
        grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
        gap: 1rem;
        margin-bottom: 1.5rem;
    }
    .autumn-stat-card {
        background: var(--surface);
        border-radius: var(--radius);
        box-shadow: var(--shadow);
        padding: 1.25rem;
    }
    .autumn-stat-card__label { font-size: 0.8125rem; color: var(--text-muted); font-weight: 500; }
    .autumn-stat-card__value { font-size: 1.75rem; font-weight: 700; margin-top: 0.25rem; }
    .autumn-stat-card__link { font-size: 0.8125rem; margin-top: 0.375rem; }
    .jobs-counter-grid {
        display: grid;
        grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
        gap: 0.75rem;
        margin-bottom: 1rem;
    }
    .jobs-counter {
        border: 1px solid var(--border);
        border-radius: var(--radius);
        padding: 0.875rem;
        background: var(--bg);
    }
    .jobs-counter strong {
        display: block;
        font-size: 1.35rem;
        line-height: 1.1;
        margin-top: 0.2rem;
    }
    .job-error summary {
        cursor: pointer;
        color: var(--danger);
    }
    .job-error pre {
        margin-top: 0.5rem;
        white-space: pre-wrap;
        word-break: break-word;
        background: var(--danger-light);
        border-radius: 0.375rem;
        padding: 0.5rem;
        max-width: 32rem;
    }
    .job-blocked {
        color: var(--warning-text);
        font-weight: 600;
    }
    .job-actions {
        display: flex;
        gap: 0.375rem;
        flex-wrap: wrap;
    }
    .job-actions form { display: inline; }

    /* Breadcrumbs */
    .breadcrumbs {
        font-size: 0.875rem;
        color: var(--text-muted);
        margin-bottom: 1rem;
    }
    .breadcrumbs a { color: var(--text-muted); }
    .breadcrumbs a:hover { color: var(--primary); }
    .breadcrumbs .sep { margin: 0 0.5rem; }

    /* Detail view */
    .detail-grid {
        display: grid;
        grid-template-columns: 160px 1fr;
        gap: 0;
    }
    .detail-label {
        padding: 0.75rem;
        font-weight: 500;
        color: var(--text-muted);
        font-size: 0.875rem;
        border-bottom: 1px solid var(--border);
        background: var(--bg);
    }
    .detail-value {
        padding: 0.75rem;
        font-size: 0.875rem;
        border-bottom: 1px solid var(--border);
        word-break: break-word;
    }

    /* Responsive */
    @media (max-width: 768px) {
        .admin-sidebar { display: none; }
        .admin-main { margin-left: 0; }
        .stats-grid { grid-template-columns: 1fr 1fr; }
    }
    ";

// ── Impersonation banner ────────────────────────────────────────────

/// Styles for the impersonation banner ([`impersonation_banner`]).
///
/// The admin layout already includes these. An application that embeds the
/// banner in its **own** layout — the surface an operator actually sees while
/// impersonating a non-admin user — should drop this into its stylesheet or a
/// `<style>` block. Deliberately class-based rather than inline `style`
/// attributes, so it survives a nonce-based `style-src` CSP.
pub const IMPERSONATION_BANNER_CSS: &str = "
    .autumn-impersonation-banner {
        position: sticky;
        top: 0;
        z-index: 1000;
        display: flex;
        flex-wrap: wrap;
        gap: 0.75rem;
        align-items: center;
        justify-content: space-between;
        padding: 0.6rem 1rem;
        background: #b45309;
        color: #fff;
        font: 500 0.9rem/1.4 system-ui, -apple-system, sans-serif;
        box-shadow: 0 1px 3px rgb(0 0 0 / 25%);
    }
    .autumn-impersonation-banner__text { margin: 0; }
    .autumn-impersonation-banner__who { font-weight: 700; }
    .autumn-impersonation-banner__form { margin: 0; }
    .autumn-impersonation-banner__stop {
        padding: 0.35rem 0.85rem;
        border: 1px solid rgb(255 255 255 / 60%);
        border-radius: 4px;
        background: transparent;
        color: inherit;
        font: inherit;
        cursor: pointer;
    }
    .autumn-impersonation-banner__stop:hover { background: rgb(255 255 255 / 15%); }
    .autumn-impersonation-banner__stop:focus-visible {
        outline: 2px solid #fff;
        outline-offset: 2px;
    }
";

/// Everything the impersonation banner needs to render.
///
/// Built from an [`ImpersonationState`](autumn_web::auth::impersonation::ImpersonationState)
/// plus the request's CSRF token; see
/// [`impersonation_banner_for`](crate::impersonation_banner_for) for the
/// one-call version that reads both from the request.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ImpersonationBanner {
    /// The user the session is currently acting as.
    pub effective_user_id: String,
    /// The real operator behind the session.
    pub impersonator_id: String,
    /// Prefix the admin plugin is mounted at; the revert form posts to
    /// `{admin_prefix}/impersonate/stop`.
    pub admin_prefix: String,
    /// CSRF token for that form. Empty when no `CsrfLayer` is installed, in
    /// which case the hidden field is omitted entirely.
    pub csrf_token: String,
    /// Configured CSRF form-field name (defaults to `_csrf` when empty).
    pub csrf_form_field: String,
    /// Path the browser returns to after reverting. Empty means "the admin
    /// panel"; the revert route re-validates it as a same-origin relative path
    /// either way, so it can never become an open redirect.
    pub return_to: String,
}

impl ImpersonationBanner {
    /// Build the banner view-model for an active impersonation.
    #[must_use]
    pub fn new(
        state: &autumn_web::auth::impersonation::ImpersonationState,
        admin_prefix: &str,
        csrf_token: &str,
        csrf_form_field: &str,
    ) -> Self {
        Self {
            effective_user_id: state.effective_user_id.as_str().to_owned(),
            impersonator_id: state.impersonator_id.as_str().to_owned(),
            admin_prefix: admin_prefix.to_owned(),
            csrf_token: csrf_token.to_owned(),
            csrf_form_field: csrf_form_field.to_owned(),
            return_to: String::new(),
        }
    }

    /// Return the operator to `path` after reverting, instead of to the admin
    /// panel. Worth setting when the banner is embedded in the application's
    /// own layout. Re-validated server-side on the revert route.
    #[must_use]
    pub fn returning_to(mut self, path: impl Into<String>) -> Self {
        self.return_to = path.into();
        self
    }

    /// The CSRF field name to render, defaulting to Autumn's `_csrf`.
    fn csrf_field(&self) -> &str {
        if self.csrf_form_field.is_empty() {
            "_csrf"
        } else {
            &self.csrf_form_field
        }
    }
}

/// Render the persistent "Viewing as … — Stop impersonating" banner.
///
/// The revert is a single `POST` to the plugin's stop route, which is mounted
/// **outside** the admin role gate — so an operator impersonating a user
/// without the admin role can always get back to their own session.
///
/// Embed it at the top of `<body>` in your application's layout:
///
/// ```rust,ignore
/// let banner = autumn_admin_plugin::impersonation_banner_for(
///     &state, &session, "/admin", csrf.token(), csrf.form_field(),
/// ).await;
/// html! {
///     body {
///         @if let Some(banner) = banner { (banner) }
///         main { (content) }
///     }
/// }
/// ```
#[must_use]
pub fn impersonation_banner(banner: &ImpersonationBanner) -> Html {
    let stop_action = format!(
        "{}/impersonate/stop",
        banner.admin_prefix.trim_end_matches('/')
    );
    html! {
        div class="autumn-impersonation-banner" role="status" aria-live="polite" {
            p class="autumn-impersonation-banner__text" {
                "Viewing as "
                span class="autumn-impersonation-banner__who" { (banner.effective_user_id) }
                " — impersonated by "
                span class="autumn-impersonation-banner__who" { (banner.impersonator_id) }
            }
            form class="autumn-impersonation-banner__form" method="post" action=(stop_action) {
                @if !banner.csrf_token.is_empty() {
                    input type="hidden" name=(banner.csrf_field()) value=(banner.csrf_token);
                }
                @if !banner.return_to.is_empty() {
                    input type="hidden" name="return_to" value=(banner.return_to);
                }
                button type="submit" class="autumn-impersonation-banner__stop" {
                    "Stop impersonating"
                }
            }
        }
    }
}

// ── Layout ──────────────────────────────────────────────────────────

/// Layout-wide values that every admin page shares.
///
/// A handler builds one `AdminChrome` per request and passes it to the
/// page function. The page adds only its own data.
#[derive(Clone, Copy)]
pub struct AdminChrome<'a> {
    /// Registered models. Drives the sidebar.
    pub registry: &'a AdminRegistry,
    /// URL prefix the admin panel is mounted at.
    pub prefix: &'a str,
    /// URL prefix of the actuator UI.
    pub actuator_prefix: &'a str,
    /// CSRF token. Empty when no `CsrfLayer` is installed.
    pub csrf_token: &'a str,
    /// Name of the CSRF form field.
    pub csrf_form_field: &'a str,
    /// Name of the CSRF request header.
    pub csrf_token_header: &'a str,
    /// Flash messages to show on this page.
    pub messages: &'a [FlashMessage],
    /// Whether the sidebar links to the runtime config page.
    pub show_config: bool,
    /// Impersonation banner, if the session is impersonating.
    pub impersonation: Option<&'a ImpersonationBanner>,
    /// The user's theme from the `autumn.theme` cookie (#3396).
    pub theme: autumn_web::ui::theme::Theme,
}

/// Model-list data that is specific to `model_list_page`.
#[derive(Clone, Copy)]
pub struct ModelListView<'a> {
    pub model_slug: &'a str,
    pub model_name_plural: &'a str,
    pub fields: &'a [AdminField],
    pub actions: &'a [AdminAction],
    pub result: &'a ListResult,
    pub search_query: &'a str,
    pub sort_by: Option<&'a str>,
    pub sort_dir: SortDirection,
    /// Active filters (already validated by the handler). Carried into
    /// every generated sort and pagination URL, so navigation keeps them.
    pub filters: &'a [(String, String)],
    pub supports_csv_export: bool,
    pub supports_csv_import: bool,
}

/// Record data that is specific to `model_detail_page`.
#[derive(Clone, Copy)]
pub struct ModelDetailView<'a> {
    pub model_slug: &'a str,
    pub model_name: &'a str,
    pub model_name_plural: &'a str,
    pub fields: &'a [AdminField],
    pub record: &'a Value,
    pub record_display: &'a str,
    /// Path-based ID from the handler. It is authoritative: the edit and
    /// delete links must route to the record the URL named, not to an ID
    /// that appears in the JSON payload.
    pub id: i64,
    pub has_history: bool,
}

/// Form data that is specific to `model_form_page`.
#[derive(Clone, Copy)]
pub struct ModelFormView<'a> {
    pub model_slug: &'a str,
    pub model_name: &'a str,
    pub model_name_plural: &'a str,
    pub fields: &'a [AdminField],
    pub record: Option<&'a Value>,
    /// Path-based ID from the handler on edit pages. `None` for the "new"
    /// form. Never trust the JSON payload for mutation routing.
    pub id: Option<i64>,
    /// Names of fields in `record` whose value is raw, unvalidated form
    /// input from a failed submission, not a stored or coerced value. See
    /// `render_form_widget`. Empty for every ordinary render.
    pub raw_fields: &'a [&'a str],
}

/// Room for a whole page: the inline CSS, then the layout and the content.
/// A longer page grows the buffer.
const PAGE_BUFFER: usize = TOKENS_CSS.len()
    + FLASH_CSS.len()
    + ADMIN_CSS.len()
    + IMPERSONATION_BANNER_CSS.len()
    + 20 * 1024;

/// Render the full admin page layout with sidebar navigation.
///
/// `content` is written straight into the page's buffer, so give it an
/// [`html_lazy!`] block and not a finished [`Html`].
pub fn admin_layout(
    chrome: &AdminChrome<'_>,
    active_slug: Option<&str>,
    title: &str,
    content: &impl ToHtml,
) -> Html {
    let AdminChrome {
        registry,
        prefix,
        actuator_prefix,
        csrf_token,
        csrf_token_header,
        messages,
        show_config,
        impersonation,
        theme,
        ..
    } = *chrome;
    // Each nav item's href is computed once here and reused both to
    // synthesize current_path (so nav_link's own path-comparison logic
    // decides which sidebar item is active) and as the anchor's href below —
    // so the "/jobs" and "/config" route suffixes each appear as a literal
    // exactly once.
    let jobs_href = format!("{prefix}/jobs");
    let config_href = format!("{prefix}/config");
    let current_path = match active_slug {
        None => prefix.to_owned(),
        Some(JOBS_NAV_SLUG) => jobs_href.clone(),
        Some(RUNTIME_CONFIG_NAV_SLUG) => config_href.clone(),
        Some(slug) => format!("{prefix}/{slug}"),
    };

    let mut nav_items = vec![NavItem::link(prefix, "Dashboard")];
    if registry.model_count() > 0 {
        nav_items.push(NavItem::section("Models"));
        nav_items.extend(registry.iter().map(|(slug, model)| {
            NavItem::link(format!("{prefix}/{slug}"), model.display_name_plural())
        }));
    }
    nav_items.push(NavItem::section("System"));
    nav_items.push(NavItem::link(jobs_href, "Jobs"));
    if show_config {
        nav_items.push(NavItem::link(config_href, "Runtime Config"));
    }
    nav_items.push(NavItem::plain_link(
        format!("{actuator_prefix}/ui"),
        "Actuator",
    ));
    let sidebar_nav = NavBarConfig::new()
        .brand_html(html! { "🍂 Autumn Admin" }, None)
        .items(nav_items)
        .aria_label("Admin navigation")
        .layout(NavBarLayout::Sidebar)
        .class("admin-sidebar");

    let page = html_lazy! {
        (DOCTYPE)
        html lang="en" data-theme=[theme.data_theme()] {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                // CSRF token for HTMX requests (hx-delete, hx-post). The
                // companion `js/autumn-htmx-csrf.js` script reads this meta tag
                // and attaches the configured header to outgoing htmx requests.
                // The admin JS multipart handler uses data-header to send the
                // right header name when security.csrf.token_header is customised.
                meta name="csrf-token" content=(csrf_token) data-header=(csrf_token_header);
                title { (title) " — Autumn Admin" }
                // `asset_url` hands out the content-hashed URLs of the
                // framework's scripts (or an app's pinned htmx, when vendored).
                script src=(autumn_web::assets::asset_url("js/htmx.min.js")) {}
                script src=(autumn_web::assets::asset_url("js/autumn-htmx-csrf.js")) {}
                // Reveals/wires up nav_bar's hamburger toggle and any future
                // dropdown menu; the sidebar itself stays fully visible/hidden
                // via the .admin-sidebar media-query rule below, not the
                // toggle, so its own toggle button is kept CSS-hidden always.
                script src=(autumn_web::assets::asset_url("js/autumn-widgets.js")) defer {}
                // External so it runs under the default CSP `script-src 'self'`.
                (crate::routes::ASSETS.script_tag("admin.js"))
                style {
                    (Html::from_already_escaped_const(TOKENS_CSS))
                    (Html::from_already_escaped_const(FLASH_CSS))
                    (Html::from_already_escaped_const(ADMIN_CSS))
                    (Html::from_already_escaped_const(IMPERSONATION_BANNER_CSS))
                }
            }
            body {
                // Skip-to-content link — first focusable element for keyboard users.
                a href="#admin-main" class="admin-skip-link" { "Skip to main content" }
                // Persistent impersonation banner (#1394): rendered above the
                // whole layout so it is on every admin page the operator loads.
                @if let Some(banner) = impersonation {
                    (impersonation_banner(banner))
                }
                div class="admin-layout" {
                    // Sidebar navigation landmark
                    header role="banner" {
                        (nav_bar(&current_path, &sidebar_nav))
                    }
                    // Main content landmark
                    main id="admin-main" class="admin-main" {
                        (flash_messages(messages))
                        (content)
                    }
                }
            }
        }
    };
    page.to_html_with_buffer(String::with_capacity(PAGE_BUFFER))
}

// ── Jobs dashboard ──────────────────────────────────────────────────

fn csrf_hidden_input(csrf_token: &str, csrf_form_field: &str) -> Html {
    html! {
        input type="hidden" name=(csrf_form_field) value=(csrf_token);
    }
}

/// Render the built-in jobs admin dashboard.
pub fn jobs_page(chrome: &AdminChrome<'_>, snapshot: &JobAdminSnapshot) -> Html {
    let AdminChrome {
        prefix,
        csrf_token,
        csrf_form_field,
        ..
    } = *chrome;
    let content = html_lazy! {
        div class="breadcrumbs" {
            a href=(prefix) { "Admin" }
            span class="sep" { "›" }
            span { "Jobs" }
        }

        h1 style="font-size: 1.5rem; font-weight: 700; margin-bottom: 1rem;" {
            "Jobs"
        }

        (jobs_counters(snapshot, prefix))

        (job_list_card(
            "Enqueued",
            "Work waiting for a worker, including jobs waiting on a concurrency slot.",
            &snapshot.enqueued,
            "enqueued_page",
            csrf_token,
            csrf_form_field,
            prefix,
        ))
        (job_list_card(
            "Scheduled",
            "Delayed one-shot jobs waiting for their due time. Cancel before they run.",
            &snapshot.scheduled,
            "scheduled_page",
            csrf_token,
            csrf_form_field,
            prefix,
        ))
        (job_list_card(
            "Running",
            "Work currently executing in this runtime.",
            &snapshot.running,
            "running_page",
            csrf_token,
            csrf_form_field,
            prefix,
        ))
        (job_list_card(
            "Completed (last 24h)",
            "Recently completed work retained by the bounded dashboard history.",
            &snapshot.completed,
            "completed_page",
            csrf_token,
            csrf_form_field,
            prefix,
        ))
        (job_list_card(
            "Failed (last 7d)",
            "Terminal failures available for retry or discard.",
            &snapshot.failed,
            "failed_page",
            csrf_token,
            csrf_form_field,
            prefix,
        ))
        (job_schedules_card(&snapshot.schedules))

        p style="font-size: 0.8125rem; color: var(--text-muted); margin-top: 1rem;" {
            "Default backend history is bounded to " (snapshot.bounded_history_limit)
            " lifecycle entries; counter refreshes use bounded in-memory reads."
        }
    };

    admin_layout(chrome, Some(JOBS_NAV_SLUG), "Jobs", &content)
}

/// Render the HTMX-refreshable job counter fragment.
pub fn jobs_counters(counts: impl Into<JobAdminCounts>, prefix: &str) -> Html {
    let counts = counts.into();
    html! {
        div id="jobs-counters"
            class="jobs-counter-grid"
            hx-get={ (prefix) "/jobs/counters" }
            hx-trigger="load, every 2s"
            hx-swap="outerHTML" {
            (job_counter("Enqueued", counts.enqueued))
            (job_counter("Scheduled", counts.scheduled))
            (job_counter("Running", counts.running))
            (job_counter("Completed 24h", counts.completed))
            (job_counter("Failed 7d", counts.failed))
        }
    }
}

fn job_counter(label: &str, value: u64) -> Html {
    html! {
        div class="jobs-counter" {
            span class="autumn-stat-card__label" { (label) }
            strong { (value) }
        }
    }
}

fn job_list_card(
    title: &str,
    description: &str,
    page: &JobAdminPage,
    page_param: &str,
    csrf_token: &str,
    csrf_form_field: &str,
    prefix: &str,
) -> Html {
    let header_action = html! {
        span style="font-size: 0.875rem; color: var(--text-muted);" {
            (page.total) " total"
        }
    };
    let title_markup = html! {
        (title)
        span style="display: block; font-size: 0.8125rem; color: var(--text-muted); margin-top: 0.25rem; font-weight: 400;" {
            (description)
        }
    };
    let body = html! {
        div class="table-wrap" {
            table {
                thead {
                    tr {
                        th { "Job" }
                        th { "Enqueued At" }
                        th { "Started At" }
                        th { "Finished At" }
                        th { "Attempts" }
                        th { "Principal" }
                        th { "Correlation" }
                        th { "Last Error" }
                        th { "Actions" }
                    }
                }
                tbody {
                    @if page.records.is_empty() {
                        tr {
                            td colspan="9" style="text-align: center; padding: 1.5rem; color: var(--text-muted);" {
                                "No jobs."
                            }
                        }
                    }
                    @for record in &page.records {
                        (job_row(record, csrf_token, csrf_form_field, prefix))
                    }
                }
            }
        }
        (jobs_pagination(page, page_param, prefix))
    };
    card(
        &body,
        &CardConfig::new()
            .title_html(title_markup)
            .header_action(header_action),
    )
}

fn job_row(record: &JobAdminRecord, csrf_token: &str, csrf_form_field: &str, prefix: &str) -> Html {
    html! {
        tr {
            td {
                strong { (record.name) }
                div style="font-size: 0.75rem; color: var(--text-muted);" {
                    (record.status.label())
                    @if record.blocked_on_concurrency {
                        " · " span class="job-blocked" { "waiting on a concurrency slot" }
                    }
                    " · queue " (record.queue) " · " (record.id)
                    @if let Some(due) = record.scheduled_for.as_deref() {
                        " · due " (due)
                    }
                }
            }
            td { (optional_text(record.enqueued_at.as_deref())) }
            td { (optional_text(record.started_at.as_deref())) }
            td { (optional_text(record.finished_at.as_deref())) }
            td { (record.attempt) "/" (record.max_attempts) }
            td { (optional_text(record.principal_id.as_ref().map(autumn_web::auth::PrincipalId::as_str))) }
            td { (optional_text(record.correlation_id.as_deref())) }
            td { (job_error(record)) }
            td { (job_actions(record, csrf_token, csrf_form_field, prefix)) }
        }
    }
}

fn job_error(record: &JobAdminRecord) -> Html {
    let Some(error) = record.last_error.as_deref() else {
        return html! { span style="color: var(--text-muted);" { "—" } };
    };
    if record.status == JobAdminStatus::Failed {
        html! {
            details class="job-error" {
                summary { (truncate_display(error, 80)) }
                pre { (error) }
            }
        }
    } else {
        html! { (truncate_display(error, 80)) }
    }
}

fn job_actions(
    record: &JobAdminRecord,
    csrf_token: &str,
    csrf_form_field: &str,
    prefix: &str,
) -> Html {
    html! {
        div class="job-actions" {
            @if record.status == JobAdminStatus::Failed {
                (job_action_form(prefix, record.id.as_str(), "retry", "Retry", "btn btn-sm btn-primary", csrf_token, csrf_form_field))
                (job_action_form(prefix, record.id.as_str(), "discard", "Discard", "btn btn-sm btn-danger", csrf_token, csrf_form_field))
            } @else if record.status == JobAdminStatus::Enqueued || record.status == JobAdminStatus::Scheduled {
                (job_action_form(prefix, record.id.as_str(), "cancel", "Cancel", "btn btn-sm btn-danger", csrf_token, csrf_form_field))
            } @else {
                span style="color: var(--text-muted);" { "—" }
            }
        }
    }
}

fn job_action_form(
    prefix: &str,
    id: &str,
    action: &str,
    label: &str,
    class_name: &str,
    csrf_token: &str,
    csrf_form_field: &str,
) -> Html {
    html! {
        form method="post" action={ (prefix) "/jobs/" (id) "/" (action) } {
            (csrf_hidden_input(csrf_token, csrf_form_field))
            button type="submit" class=(class_name) {
                (label)
            }
        }
    }
}

fn jobs_pagination(page: &JobAdminPage, page_param: &str, prefix: &str) -> Html {
    if page.total_pages() <= 1 {
        return html! {};
    }
    let meta = page_meta(page.page, page.per_page, page.total, page.total_pages());
    let base = format!("{prefix}/jobs");
    let opts = PagerOptions::new(&base).page_param(page_param).window(1);
    html! {
        div class="pagination" {
            div {
                "Page " (page.page) " of " (page.total_pages())
            }
            (pagination_nav(&meta, &opts))
        }
    }
}

fn job_schedules_card(schedules: &[JobScheduleSummary]) -> Html {
    let body = html! {
        div class="table-wrap" {
            table {
                thead {
                    tr {
                        th { "Name" }
                        th { "Schedule" }
                        th { "Next Run At" }
                        th { "Last Run Status" }
                    }
                }
                tbody {
                    @if schedules.is_empty() {
                        tr {
                            td colspan="4" style="text-align: center; padding: 1.5rem; color: var(--text-muted);" {
                                "No scheduled tasks registered."
                            }
                        }
                    }
                    @for schedule in schedules {
                        tr {
                            td { (schedule.name) }
                            td { (schedule.schedule) }
                            td { (optional_text(schedule.next_run_at.as_deref())) }
                            td { (optional_text(schedule.last_run_status.as_deref())) }
                        }
                    }
                }
            }
        }
    };
    card(&body, &CardConfig::new().title("Recurring Schedules"))
}

fn optional_text(value: Option<&str>) -> Html {
    value.filter(|value| !value.is_empty()).map_or_else(
        || html! { span style="color: var(--text-muted);" { "—" } },
        |value| html! { (value) },
    )
}

// ── Dashboard ───────────────────────────────────────────────────────

/// Render the admin dashboard with model counts.
pub fn dashboard_page(
    chrome: &AdminChrome<'_>,
    model_counts: &[(&str, &str, u64)], // (slug, display_name_plural, count)
) -> Html {
    let AdminChrome {
        prefix,
        actuator_prefix,
        ..
    } = *chrome;
    let content = html_lazy! {
        h1 style="font-size: 1.5rem; font-weight: 700; margin-bottom: 1.5rem;" {
            "Dashboard"
        }

        div class="stats-grid" {
            @for (slug, name, count) in model_counts {
                (stat_card(name, &count.to_string(), Some((&format!("{prefix}/{slug}"), "View all →"))))
            }
        }

        // Actuator summary (loaded via HTMX)
        ({
            let action = html! {
                a href={ (actuator_prefix) "/ui" } class="btn btn-sm" { "Full Dashboard →" }
            };
            let body = html! {
                div hx-get={ (actuator_prefix) "/ui/metrics" } hx-trigger="load, every 5s" {
                    "Loading metrics…"
                }
            };
            card(&body, &CardConfig::new().title("System Health").header_action(action))
        })
    };
    admin_layout(chrome, None, "Dashboard", &content)
}

// ── Model list view ─────────────────────────────────────────────────

/// Render the list view for a model (table + search + pagination).
#[allow(clippy::too_many_lines)]
pub fn model_list_page(chrome: &AdminChrome<'_>, view: &ModelListView<'_>) -> Html {
    let AdminChrome {
        prefix,
        csrf_token,
        csrf_form_field,
        ..
    } = *chrome;
    let ModelListView {
        model_slug,
        model_name_plural,
        fields,
        actions,
        result,
        search_query,
        sort_by,
        sort_dir,
        filters,
        supports_csv_export,
        supports_csv_import,
        ..
    } = *view;
    // Password fields are documented as write-only — never surface their
    // values (raw or hashed) in the index view. Hidden fields are
    // documented as "shown in detail, not editable" — so they should
    // also stay out of the list view, regardless of `list_display`.
    let list_fields: Vec<_> = fields
        .iter()
        .filter(|f| {
            f.list_display && !matches!(f.kind, AdminFieldKind::Password | AdminFieldKind::Hidden)
        })
        .collect();
    let search_enc = url_encode(search_query);
    // Pre-encode active filters into a `&filter.<k>=<v>` suffix so
    // sort/pagination links carry filter state forward without rebuilding it.
    let filters_enc = encode_filter_suffix(filters);
    // Export URL preserves the current search/sort/filter state so "Download CSV"
    // exports exactly the rows shown on the page, not the whole table.
    let export_csv_url = {
        let mut params: Vec<String> = Vec::new();
        if !search_enc.is_empty() {
            params.push(format!("q={search_enc}"));
        }
        if let Some(sort) = sort_by {
            params.push(format!("sort={}", url_encode(sort)));
            params.push(format!("dir={}", sort_dir.as_str()));
        }
        for (k, v) in filters {
            params.push(format!("filter.{}={}", url_encode(k), url_encode(v)));
        }
        if params.is_empty() {
            format!("{prefix}/{model_slug}/export.csv")
        } else {
            format!("{prefix}/{model_slug}/export.csv?{}", params.join("&"))
        }
    };

    // `html_lazy!` moves what it names, so the two nested blocks share these.
    let list_fields = list_fields.as_slice();
    let (search_enc, filters_enc) = (search_enc.as_str(), filters_enc.as_str());
    let content = html_lazy! {
        // Breadcrumbs
        div class="breadcrumbs" {
            a href=(prefix) { "Admin" }
            span class="sep" { "›" }
            span { (model_name_plural) }
        }

        ({
            let title = html! {
                (model_name_plural)
                span style="font-weight: 400; color: var(--text-muted); margin-left: 0.5rem;" {
                    "(" (result.total) ")"
                }
            };
            let header_action = html! {
                div style="display: flex; gap: 0.5rem; align-items: center;" {
                    @if supports_csv_export {
                        a href=(export_csv_url) class="btn btn-sm"
                            title="Download all matching records as CSV" {
                            "⬇ Download CSV"
                        }
                    }
                    @if supports_csv_import {
                        a href={ (prefix) "/" (model_slug) "/import" } class="btn btn-sm"
                            title="Upload a CSV file to import records" {
                            "⬆ Import CSV"
                        }
                    }
                    a href={ (prefix) "/" (model_slug) "/new" } class="btn btn-primary" {
                        "+ Add " (model_slug.trim_end_matches('s'))
                    }
                }
            };
            // About one row's markup, so a page of rows seldom regrows the buffer.
            let row_bytes = 320 + 48 * list_fields.len();
            let body_bytes = 4096 + result.records.len() * row_bytes;
            let body = html_lazy! {
                // Search. Hidden inputs preserve any active filters so both
                // full-form GET submits AND live-search HTMX requests carry
                // the filter set forward (htmx only includes the triggering
                // element by default — `hx-include="closest form"` pulls in
                // every input in the form, including the filter hiddens).
                form class="search-bar" method="get" {
                    input type="search" name="q" placeholder="Search…"
                        aria-label="Search records"
                        value=(search_query)
                        hx-get={ (prefix) "/" (model_slug) }
                        hx-trigger="input changed delay:300ms"
                        hx-include="closest form"
                        hx-target="closest .autumn-card"
                        hx-select=".autumn-card > *"
                        hx-push-url="true" {}
                    @for (k, v) in filters {
                        input type="hidden" name={ "filter." (k) } value=(v);
                    }
                }

                // Bulk-action form wraps the table so the row checkboxes
                // submit alongside the action selector.
                form method="post" action={ (prefix) "/" (model_slug) "/actions" } {
                    (csrf_hidden_input(csrf_token, csrf_form_field))

                // Table
                div class="table-wrap" {
                    table {
                        thead {
                            tr {
                                th class="checkbox-cell" {
                                    // Wired up by admin.js via event delegation on #select-all.
                                    input type="checkbox" id="select-all" aria-label="Select all rows";
                                }
                                @for field in list_fields {
                                    @let is_sorted = sort_by == Some(field.name);
                                    @let next_dir = if is_sorted { sort_dir.flipped() } else { SortDirection::Asc };
                                    th {
                                        @if field.sortable {
                                            a href={ (prefix) "/" (model_slug) "?sort=" (field.name) "&dir=" (next_dir.as_str())
                                                @if !search_enc.is_empty() { "&q=" (search_enc) }
                                                (filters_enc)
                                            }
                                            style="color: inherit; text-decoration: none;" {
                                                (field.label)
                                                @if is_sorted {
                                                    span class="sort-icon" {
                                                        @if matches!(sort_dir, SortDirection::Asc) { "▲" } @else { "▼" }
                                                    }
                                                }
                                            }
                                        } @else {
                                            (field.label)
                                        }
                                    }
                                }
                                th { "Actions" }
                            }
                        }
                        tbody {
                            @if result.records.is_empty() {
                                tr {
                                    td colspan=(list_fields.len() + 2)
                                        style="text-align: center; padding: 2rem; color: var(--text-muted);" {
                                        "No records found."
                                    }
                                }
                            }
                            @for record in &result.records {
                                @let row_id = record_id(record);
                                tr {
                                    td class="checkbox-cell" {
                                        // Only emit a bulk-action checkbox for rows with a
                                        // routable id — otherwise the form would post id="" or
                                        // the wrong record.
                                        @if let Some(id) = row_id {
                                            input type="checkbox" class="row-check"
                                                aria-label="Select row"
                                                name="ids" value=(id);
                                        }
                                    }
                                    @for field in list_fields {
                                        td { (CellValue { record, field }) }
                                    }
                                    td {
                                        @if let Some(id) = row_id {
                                            a href={ (prefix) "/" (model_slug) "/" (id) }
                                                class="btn btn-sm" { "View" }
                                            " "
                                            a href={ (prefix) "/" (model_slug) "/" (id) "/edit" }
                                                class="btn btn-sm" { "Edit" }
                                        } @else {
                                            // Surface the issue rather than rendering links to /0.
                                            span style="color: var(--text-muted); font-size: 0.75rem;" {
                                                "no id"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                    // Bulk-action bar — only rendered when the model declares
                    // at least one action. Sits below the table inside the
                    // wrapping form.
                    @if !actions.is_empty() {
                        div class="action-bar" {
                            label for="bulk-action" { "With selected:" }
                            select name="action" id="bulk-action" class="form-input"
                                style="width: auto; display: inline-block;" {
                                @for a in actions {
                                    option value=(a.name) data-confirm=[a.confirm.then_some("1")] {
                                        (a.label)
                                    }
                                }
                            }
                            button type="submit" class="btn" data-bulk-submit="1" {
                                "Apply"
                            }
                        }
                    }

                } // /form

                // Shared confirm dialog for destructive bulk actions — rendered
                // once per page when at least one declared action requires
                // confirmation. admin.js intercepts the bulk form's submit,
                // shows this dialog instead of window.confirm(), and fills in
                // [data-bulk-confirm-detail] with the action/count description.
                @if actions.iter().any(|a| a.confirm) {
                    (modal(
                        "admin-bulk-confirm",
                        "Confirm bulk action",
                        &html! { p data-bulk-confirm-detail {} },
                        &ModalConfig::new().footer(html! {
                            (modal_close_button("Cancel", "admin-bulk-confirm", Some("btn")))
                            button type="button" class="btn btn-danger"
                                command="close" commandfor="admin-bulk-confirm"
                                data-modal-close="admin-bulk-confirm" data-bulk-confirm {
                                "Confirm"
                            }
                        }),
                    ))
                }

                // Pagination
                @if result.total_pages() > 1 {
                    (render_pagination(result, model_slug, search_enc, sort_by, sort_dir, filters_enc, prefix))
                }
            }
            .to_html_with_buffer(String::with_capacity(body_bytes));
            card(&body, &CardConfig::new().title_html(title).header_action(header_action))
        })
    };
    admin_layout(chrome, Some(model_slug), model_name_plural, &content)
}

// ── CSV import form ──────────────────────────────────────────────────

/// Render the CSV import upload form.
pub fn model_import_form_page(
    chrome: &AdminChrome<'_>,
    model_slug: &str,
    model_name_plural: &str,
) -> Html {
    let AdminChrome {
        prefix,
        csrf_token,
        csrf_form_field,
        ..
    } = *chrome;
    let content = html_lazy! {
        div class="breadcrumbs" {
            a href=(prefix) { "Admin" }
            span class="sep" { "›" }
            a href={ (prefix) "/" (model_slug) } { (model_name_plural) }
            span class="sep" { "›" }
            span { "Import CSV" }
        }

        ({
            let title = html! { "Import " (model_name_plural) " from CSV" };
            let body = html! {
                p style="color: var(--text-muted); margin-bottom: 1rem;" {
                    "Upload a CSV file with a header row. Column names must match the model's field names."
                }

                form id="autumn-csv-import-form"
                    method="post"
                    action={ (prefix) "/" (model_slug) "/import?" (csrf_form_field) "=" (csrf_token) }
                    enctype="multipart/form-data" {

                    (csrf_hidden_input(csrf_token, csrf_form_field))

                    div style="margin-bottom: 1rem;" {
                        label for="csv-file" style="display: block; margin-bottom: 0.25rem; font-weight: 500;" {
                            "CSV File"
                        }
                        input type="file" id="csv-file" name="file"
                            accept=".csv,text/csv"
                            required
                            class="form-input" {}
                    }

                    div style="margin-bottom: 1.5rem;" {
                        label for="import-mode" style="display: block; margin-bottom: 0.25rem; font-weight: 500;" {
                            "Import Mode"
                        }
                        select id="import-mode" name="mode" class="form-input"
                            style="width: auto; display: inline-block;" {
                            option value="insert" selected { "Insert (add as new records)" }
                            option value="dry_run" { "Dry Run (validate only, no writes)" }
                        }
                    }

                    div style="display: flex; gap: 0.75rem; align-items: center;" {
                        button type="submit" class="btn btn-primary" { "Upload and Import" }
                        a href={ (prefix) "/" (model_slug) } class="btn" { "Cancel" }
                    }
                }

                div style="margin-top: 2rem; padding-top: 1rem; border-top: 1px solid var(--border);" {
                    h3 style="font-size: 0.875rem; font-weight: 600; margin-bottom: 0.5rem;" {
                        "Tips"
                    }
                    ul style="color: var(--text-muted); font-size: 0.875rem; padding-left: 1.25rem;" {
                        li { "The first row must be a header row with column names." }
                        li { "Column names must match the model's field names." }
                        li { "Use Dry Run to preview the import and catch errors before writing." }
                        li {
                            "Download a template: "
                            a href={ (prefix) "/" (model_slug) "/export.csv" } { "export.csv" }
                        }
                    }
                }
            };
            card(&body, &CardConfig::new().title_html(title))
        })
    };

    admin_layout(chrome, Some(model_slug), model_name_plural, &content)
}

/// Render the result page after a CSV import.
pub fn model_import_result_page(
    chrome: &AdminChrome<'_>,
    model_slug: &str,
    model_name_plural: &str,
    report: &AdminImportReport,
    mode: CsvImportMode,
) -> Html {
    let AdminChrome { prefix, .. } = *chrome;
    let mode_label = match mode {
        CsvImportMode::DryRun => "Dry Run",
        CsvImportMode::Insert => "Insert",
    };
    let total = report.inserted + report.updated + report.skipped + report.errors.len() as u64;

    let content = html_lazy! {
        div class="breadcrumbs" {
            a href=(prefix) { "Admin" }
            span class="sep" { "›" }
            a href={ (prefix) "/" (model_slug) } { (model_name_plural) }
            span class="sep" { "›" }
            span { "Import Result" }
        }

        ({
            let title = html! { "Import Report — " (mode_label) };
            let body = html! {
                div style="display: grid; grid-template-columns: repeat(4, 1fr); gap: 1rem; margin-bottom: 1.5rem;" {
                    div style="text-align: center; padding: 1rem; background: var(--success-light); border-radius: 0.375rem;" {
                        div style="font-size: 1.5rem; font-weight: 700; color: var(--success);" { (report.inserted) }
                        div style="font-size: 0.75rem; color: var(--text-muted);" { "Inserted" }
                    }
                    div style="text-align: center; padding: 1rem; background: var(--primary-light); border-radius: 0.375rem;" {
                        div style="font-size: 1.5rem; font-weight: 700; color: var(--primary);" { (report.updated) }
                        div style="font-size: 0.75rem; color: var(--text-muted);" { "Updated" }
                    }
                    div style="text-align: center; padding: 1rem; background: var(--border); border-radius: 0.375rem;" {
                        div style="font-size: 1.5rem; font-weight: 700;" { (report.skipped) }
                        div style="font-size: 0.75rem; color: var(--text-muted);" { "Skipped" }
                    }
                    div style="text-align: center; padding: 1rem; background: var(--danger-light); border-radius: 0.375rem;" {
                        div style="font-size: 1.5rem; font-weight: 700; color: var(--danger);" { (report.errors.len()) }
                        div style="font-size: 0.75rem; color: var(--text-muted);" { "Errors" }
                    }
                }

                p style="color: var(--text-muted); font-size: 0.875rem; margin-bottom: 1.5rem;" {
                    "Processed " (total) " data rows."
                    @if matches!(mode, CsvImportMode::DryRun) {
                        " (Dry run — no records were written.)"
                    }
                }

                @if !report.errors.is_empty() {
                    h3 style="font-size: 0.875rem; font-weight: 600; margin-bottom: 0.75rem; color: var(--danger);" {
                        "Row Errors"
                    }
                    div class="table-wrap" {
                        table {
                            thead {
                                tr {
                                    th { "Line" }
                                    th { "Column" }
                                    th { "Message" }
                                }
                            }
                            tbody {
                                @for err in &report.errors {
                                    tr {
                                        td { (err.line) }
                                        td {
                                            @if let Some(col) = &err.column {
                                                code { (col) }
                                            } @else {
                                                span style="color: var(--text-muted);" { "—" }
                                            }
                                        }
                                        td { (err.message) }
                                    }
                                }
                            }
                        }
                    }
                }

                div style="display: flex; gap: 0.75rem; margin-top: 1.5rem;" {
                    a href={ (prefix) "/" (model_slug) } class="btn btn-primary" { "Back to list" }
                    a href={ (prefix) "/" (model_slug) "/import" } class="btn" { "Import another file" }
                }
            };
            card(&body, &CardConfig::new().title_html(title))
        })
    };

    admin_layout(chrome, Some(model_slug), model_name_plural, &content)
}

// ── Detail view ─────────────────────────────────────────────────────

/// Render the detail view for a single record.
pub fn model_detail_page(chrome: &AdminChrome<'_>, view: &ModelDetailView<'_>) -> Html {
    let AdminChrome {
        prefix,
        csrf_token,
        csrf_form_field,
        ..
    } = *chrome;
    let ModelDetailView {
        model_slug,
        model_name,
        model_name_plural,
        fields,
        record,
        record_display,
        id,
        has_history,
        ..
    } = *view;
    let content = html_lazy! {
        div class="breadcrumbs" {
            a href=(prefix) { "Admin" }
            span class="sep" { "›" }
            a href={ (prefix) "/" (model_slug) } { (model_name_plural) }
            span class="sep" { "›" }
            span { (record_display) }
        }

        ({
            let delete_url = format!("{prefix}/{model_slug}/{id}");
            let delete_dialog_id = format!("delete-confirm-{id}");
            let delete_title = format!("Delete this {model_name}?");
            let header_action = html! {
                div class="header-actions" {
                    @if has_history {
                        a href={ (prefix) "/" (model_slug) "/" (id) "/history" }
                            class="btn btn-secondary" { "History" }
                        " "
                    }
                    a href={ (prefix) "/" (model_slug) "/" (id) "/edit" }
                        class="btn btn-primary" { "Edit" }
                    " "
                    (confirm_action(
                        &delete_dialog_id,
                        "Delete",
                        &delete_url,
                        Method::DELETE,
                        csrf_token,
                        &ConfirmActionConfig::new()
                            .title(&delete_title)
                            .message(html! { p { "This action cannot be undone." } })
                            .trigger_class("btn btn-danger")
                            .confirm_class("btn btn-danger")
                            .csrf_field(csrf_form_field),
                    ))
                }
            };
            let body = html! {
                div class="detail-grid" {
                    @for field in fields {
                        div class="detail-label" { (field.label) }
                        div class="detail-value" {
                            (render_detail_value(record, field))
                        }
                    }
                }
            };
            card(&body, &CardConfig::new().title(record_display).header_action(header_action))
        })
    };
    admin_layout(chrome, Some(model_slug), record_display, &content)
}

// ── Create / Edit form ──────────────────────────────────────────────

/// Render the create or edit form for a model.
pub fn model_form_page(chrome: &AdminChrome<'_>, view: &ModelFormView<'_>) -> Html {
    let AdminChrome {
        prefix,
        csrf_token,
        csrf_form_field,
        ..
    } = *chrome;
    let ModelFormView {
        model_slug,
        model_name,
        model_name_plural,
        fields,
        record,
        id,
        raw_fields,
        ..
    } = *view;
    let is_edit = id.is_some();
    let title = if is_edit {
        format!("Edit {model_name}")
    } else {
        format!("New {model_name}")
    };

    let editable_fields: Vec<_> = fields.iter().filter(|f| f.editable).collect();

    let title = title.as_str();
    let content = html_lazy! {
        div class="breadcrumbs" {
            a href=(prefix) { "Admin" }
            span class="sep" { "›" }
            a href={ (prefix) "/" (model_slug) } { (model_name_plural) }
            span class="sep" { "›" }
            span { (title) }
        }

        ({
            let body = html! {
                form method="post"
                    action={
                        @if let Some(id) = id {
                            (prefix) "/" (model_slug) "/" (id)
                        } @else {
                            (prefix) "/" (model_slug)
                        }
                    } {
                    (csrf_hidden_input(csrf_token, csrf_form_field))

                    @for field in &editable_fields {
                        div class="form-group" {
                            label class="form-label" for=(field.name) {
                                (field.label)
                                @if field.required && !(is_edit && field.create_only) {
                                    span class="required" { "*" }
                                }
                            }
                            @if is_edit && field.create_only {
                                // Immutable-after-create: show current value as read-only text
                                // so the admin can see it but cannot change it.
                                (render_readonly_display(field, record))
                            } @else {
                                (render_form_widget(field, record, is_edit, raw_fields))
                            }
                        }
                    }

                    div style="display: flex; gap: 0.75rem; margin-top: 1.5rem;" {
                        button type="submit" class="btn btn-primary" {
                            @if is_edit { "Save Changes" } @else { "Create" }
                        }
                        a href={ (prefix) "/" (model_slug) } class="btn" {
                            "Cancel"
                        }
                    }
                }
            };
            card(&body, &CardConfig::new().title(title))
        })
    };
    admin_layout(chrome, Some(model_slug), title, &content)
}

// ── Runtime config page ─────────────────────────────────────────────

/// Render the runtime config management page.
#[allow(clippy::too_many_lines)]
pub fn config_page(chrome: &AdminChrome<'_>, entries: &[ConfigEntry]) -> Html {
    let AdminChrome {
        prefix,
        csrf_token,
        csrf_form_field,
        ..
    } = *chrome;
    let content = html_lazy! {
        div class="breadcrumbs" {
            a href=(prefix) { "Admin" }
            span class="sep" { "›" }
            span { "Runtime Config" }
        }

        h1 style="font-size: 1.5rem; font-weight: 700; margin-bottom: 0.5rem;" {
            "Runtime Config"
        }
        p style="color: var(--text-muted); margin-bottom: 1.5rem; font-size: 0.875rem;" {
            "Live-tunable operational knobs. Changes take effect immediately without a restart."
        }

        @if entries.is_empty() {
            (card(&html! {
                p style="color: var(--text-muted); padding: 1rem;" {
                    "No config keys have been registered. Declare keys with "
                    code { "ConfigRegistry::define" }
                    " and pass the service via "
                    code { "AdminPlugin::with_runtime_config" }
                    "."
                }
            }, &CardConfig::new()))
        } @else {
            (card(&html! {
                table class="table" {
                    thead {
                        tr {
                            th { "Key" }
                            th { "Type" }
                            th { "Current Value" }
                            th { "Default" }
                            th { "Status" }
                            th { "Actions" }
                        }
                    }
                    tbody {
                        @for entry in entries {
                            tr {
                                td {
                                    strong { (entry.name) }
                                    @if let Some(desc) = &entry.description {
                                        br;
                                        span style="color: var(--text-muted); font-size: 0.8125rem;" {
                                            (desc)
                                        }
                                    }
                                }
                                td { code style="font-size: 0.8125rem;" { (entry.value_type) } }
                                td { code style="font-size: 0.8125rem;" { (entry.current.to_raw()) } }
                                td {
                                    code style="font-size: 0.8125rem; color: var(--text-muted);" {
                                        (entry.default.to_raw())
                                    }
                                }
                                td {
                                    @if entry.is_overridden {
                                        span style="color: var(--warning-text); font-size: 0.8125rem; font-weight: 500;" {
                                            "overridden"
                                        }
                                    } @else {
                                        span style="color: var(--text-muted); font-size: 0.8125rem;" {
                                            "default"
                                        }
                                    }
                                }
                                td {
                                    div style="display: flex; gap: 0.5rem; flex-wrap: wrap; align-items: center;" {
                                        form method="post"
                                            action={ (prefix) "/config/" (entry.name) "/set" }
                                            style="display: flex; gap: 0.25rem; align-items: center;" {
                                            (csrf_hidden_input(csrf_token, csrf_form_field))
                                            input type="text" name="value"
                                                aria-label=(format!("Value for {}", entry.name))
                                                value=(entry.current.to_raw())
                                                style="width: 11rem; font-size: 0.8125rem; padding: 0.25rem 0.5rem; border: 1px solid var(--border); border-radius: 0.25rem;" {}
                                            button type="submit" class="btn btn-sm btn-primary" { "Save" }
                                        }
                                        @if entry.is_overridden {
                                            form method="post"
                                                action={ (prefix) "/config/" (entry.name) "/unset" } {
                                                (csrf_hidden_input(csrf_token, csrf_form_field))
                                                button type="submit" class="btn btn-sm" { "Reset" }
                                            }
                                        }
                                        a href={ (prefix) "/config/" (entry.name) "/history" }
                                            class="btn btn-sm" { "History" }
                                    }
                                }
                            }
                        }
                    }
                }
            }, &CardConfig::new()))
        }
    };
    // The config pages always show the "Runtime Config" nav link.
    let chrome = AdminChrome {
        show_config: true,
        ..*chrome
    };
    admin_layout(
        &chrome,
        Some(RUNTIME_CONFIG_NAV_SLUG),
        "Runtime Config",
        &content,
    )
}

/// Render the change history page for a single config key.
pub fn config_history_page(
    chrome: &AdminChrome<'_>,
    key: &str,
    history: &[ConfigChangeRecord],
) -> Html {
    let AdminChrome { prefix, .. } = *chrome;
    let title = format!("History: {key}");
    let title = title.as_str();
    let content = html_lazy! {
        div class="breadcrumbs" {
            a href=(prefix) { "Admin" }
            span class="sep" { "›" }
            a href={ (prefix) "/config" } { "Runtime Config" }
            span class="sep" { "›" }
            span { (key) }
        }

        h1 style="font-size: 1.5rem; font-weight: 700; margin-bottom: 1rem;" {
            "History: " (key)
        }

        (card(&html! {
            @if history.is_empty() {
                p style="color: var(--text-muted); padding: 1rem;" {
                    "No changes recorded for this key yet."
                }
            } @else {
                table class="table" {
                    thead {
                        tr {
                            th { "Timestamp (UTC)" }
                            th { "Actor" }
                            th { "Old Value" }
                            th { "New Value" }
                        }
                    }
                    tbody {
                        @for record in history {
                            tr {
                                td {
                                    code style="font-size: 0.8125rem;" {
                                        (format_timestamp(record.timestamp_secs))
                                    }
                                }
                                td { (record.actor.as_deref().unwrap_or("—")) }
                                td {
                                    @match &record.old_value {
                                        Some(v) => {
                                            code style="font-size: 0.8125rem;" { (v.to_raw()) }
                                        }
                                        None => {
                                            span style="color: var(--text-muted);" { "—" }
                                        }
                                    }
                                }
                                td {
                                    @match &record.new_value {
                                        Some(v) => {
                                            code style="font-size: 0.8125rem;" { (v.to_raw()) }
                                        }
                                        None => {
                                            span style="color: var(--text-muted); font-style: italic;" {
                                                "reset to default"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }, &CardConfig::new()))

        a href={ (prefix) "/config" } class="btn" style="margin-top: 1rem;" {
            "← Back to Runtime Config"
        }
    };
    // The config pages always show the "Runtime Config" nav link.
    let chrome = AdminChrome {
        show_config: true,
        ..*chrome
    };
    admin_layout(&chrome, Some(RUNTIME_CONFIG_NAV_SLUG), title, &content)
}

fn format_timestamp(ts: u64) -> String {
    let secs = i64::try_from(ts).unwrap_or(i64::MAX);
    autumn_web::time::Timestamp::from_second(secs).map_or_else(
        |_| ts.to_string(),
        |at| at.strftime("%Y-%m-%d %H:%M:%S").to_string(),
    )
}

// ── Rendering helpers ───────────────────────────────────────────────

/// A cell value in the list table, written straight into the page's buffer.
struct CellValue<'a> {
    record: &'a Value,
    field: &'a AdminField,
}

impl ToHtml for CellValue<'_> {
    fn append_html_to(&self, output: &mut Output) {
        let Self { record, field } = *self;
        // Defense in depth: the list-view field filter already excludes
        // `AdminFieldKind::Password`, but mask here too so we can never leak
        // a hash if a caller slips one through.
        if matches!(field.kind, AdminFieldKind::Password) {
            return output.push(html! { "••••••••" });
        }
        // At-rest encrypted columns (#805) are redacted in admin views by default.
        // Rendering decrypted plaintext is a per-field opt-in (`encrypted_visible`,
        // from `#[encrypted(admin_visible)]`) gated through the admin policy
        // machinery (#496). The flag is per-field (not a global column-name lookup)
        // so an unrelated same-named plaintext column is unaffected.
        if field.encrypted && !field.encrypted_visible {
            return output.push(html! { span title="encrypted at rest" { "••••••••" } });
        }
        // #1771: a `#[confidential]` column holds an envelope the operator cannot
        // open, so the admin shows a mask rather than base64 nobody can read. The
        // lookup is by column name, which errs toward privacy: a same-named column
        // on another table is masked too.
        if ::autumn_web::confidential::is_confidential_column_name(field.name) {
            return output.push(html! { span title="sealed for its owner" { "••••••••" } });
        }
        let val = record.get(field.name);
        match val {
            None | Some(Value::Null) => output.push(html! {
                span style="color: var(--text-muted);" { "—" }
            }),
            Some(Value::Bool(b)) => output.push(html_lazy! {
                @if *b {
                    span style="color: var(--success-text);" { "✓" }
                } @else {
                    span style="color: var(--text-muted);" { "✗" }
                }
            }),
            Some(Value::String(s)) => output.push(truncate_display(s, 80)),
            Some(v) => output.push(maud::display(v)),
        }
    }
}

#[cfg(test)]
fn render_cell_value(record: &Value, field: &AdminField) -> Html {
    CellValue { record, field }.to_html()
}

/// Percent-encode a query-component value.
///
/// Conservative: escapes everything that isn't an unreserved URL character
/// (RFC 3986 `unreserved`: `A-Z a-z 0-9 - . _ ~`). Safe for both path and
/// query contexts.
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*b as char);
            }
            other => {
                use std::fmt::Write;
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
    out
}

/// Encode active filters as a URL suffix, e.g.
/// `&filter.status=active&filter.tier=premium`. Empty when no filters are
/// active. Both keys and values are percent-encoded so values containing
/// `&`, `=`, or non-ASCII characters round-trip correctly.
fn encode_filter_suffix(filters: &[(String, String)]) -> String {
    let mut out = String::new();
    for (k, v) in filters {
        out.push_str("&filter.");
        out.push_str(&url_encode(k));
        out.push('=');
        out.push_str(&url_encode(v));
    }
    out
}

/// UTF-8-safe truncation by character count. Appends `…` if truncated.
fn truncate_display(s: &str, max_chars: usize) -> Cow<'_, str> {
    if s.chars().count() <= max_chars {
        return Cow::Borrowed(s);
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    Cow::Owned(out)
}

/// Normalize a stored date string into `YYYY-MM-DD`, the only format the
/// HTML `<input type="date">` control accepts. Leaves the input untouched
/// if it can't be parsed — the user sees whatever the backend sent rather
/// than a silently-empty field.
fn normalize_date_input(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    // Fast path: already in the right shape.
    if civil::Date::strptime("%Y-%m-%d", s).is_ok() {
        return s.to_owned();
    }
    // Fall back to full RFC 3339 (which includes the `T` + time).
    if let Some(dt) = rfc3339_wall_clock(s) {
        return dt.strftime("%Y-%m-%d").to_string();
    }
    // Finally try a naive datetime.
    if let Ok(ndt) = civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S", s) {
        return ndt.strftime("%Y-%m-%d").to_string();
    }
    s.to_owned()
}

/// The wall-clock date and time of an RFC 3339 value, in its own offset.
///
/// `2024-01-02T12:34:56+05:30` gives `2024-01-02T12:34:56`: the offset is
/// dropped, not applied. Returns `None` unless `s` has a date, a time and an
/// offset (`Z` or numeric).
fn rfc3339_wall_clock(s: &str) -> Option<civil::DateTime> {
    let pieces = jiff::fmt::temporal::Pieces::parse(s).ok()?;
    pieces.offset()?;
    Some(pieces.date().to_datetime(pieces.time()?))
}

/// Normalize a stored datetime string into `YYYY-MM-DDTHH:MM`, the only
/// format the HTML `<input type="datetime-local">` control accepts.
/// Browsers silently reject RFC 3339 with `Z`/offset; this maps common
/// backend representations onto the local-time shape the input expects.
///
/// **Wall-time preserved.** For RFC 3339 inputs with an explicit offset,
/// the offset is dropped but the local clock components are kept as-is,
/// not converted to UTC. That way an unchanged
/// edit-save round trip doesn't shift the timestamp — `12:34+05:30`
/// renders as `12:34`, posts back unchanged as `12:34`, and the model can
/// re-attach whatever offset it wants.
///
/// If parsing fails, the original string is returned unchanged — better
/// to show the server's value than silently blank the field on edit.
fn normalize_datetime_local_input(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    // Already local-shaped.
    if civil::DateTime::strptime("%Y-%m-%dT%H:%M", s).is_ok() {
        return s.to_owned();
    }
    if let Ok(ndt) = civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S", s) {
        return ndt.strftime("%Y-%m-%dT%H:%M").to_string();
    }
    // RFC 3339 with timezone — keep the local wall-clock components and
    // drop the offset (don't shift to UTC; that would mutate the value
    // on a no-op save).
    if let Some(dt) = rfc3339_wall_clock(s) {
        return dt.strftime("%Y-%m-%dT%H:%M").to_string();
    }
    s.to_owned()
}

/// Render a field value in the detail view.
fn render_detail_value(record: &Value, field: &AdminField) -> Html {
    // Encrypted columns (#805) are redacted by default in admin detail views; the
    // `encrypted_visible` opt-in shows plaintext. Per-field, not a name lookup.
    if field.encrypted && !field.encrypted_visible {
        return html! { span title="encrypted at rest" { "••••••••" } };
    }
    // #1771: a `#[confidential]` column holds an envelope the operator cannot
    // open, so the admin shows a mask rather than base64 nobody can read. The
    // lookup is by column name, which errs toward privacy: a same-named column
    // on another table is masked too.
    if ::autumn_web::confidential::is_confidential_column_name(field.name) {
        return html! { span title="sealed for its owner" { "••••••••" } };
    }
    let val = record.get(field.name);
    match val {
        None | Some(Value::Null) => html! {
            span style="color: var(--text-muted);" { "—" }
        },
        Some(Value::Bool(b)) => html! {
            @if *b { "Yes" } @else { "No" }
        },
        Some(Value::String(s)) => {
            if matches!(field.kind, AdminFieldKind::Password) {
                html! { "••••••••" }
            } else if matches!(field.kind, AdminFieldKind::TextArea | AdminFieldKind::Json) {
                html! {
                    pre style="white-space: pre-wrap; font-size: 0.8125rem; background: var(--bg); padding: 0.75rem; border-radius: 0.375rem;" {
                        (s)
                    }
                }
            } else {
                html! { (s) }
            }
        }
        // Objects and arrays pretty-printed inside <pre>; plain text so
        // Maud HTML-escapes attacker-controlled content. `from_already_escaped` here
        // would be a stored-XSS sink.
        Some(v) => html! {
            pre style="white-space: pre-wrap; font-size: 0.8125rem; background: var(--bg); padding: 0.75rem; border-radius: 0.375rem;" {
                (serde_json::to_string_pretty(v).unwrap_or_default())
            }
        },
    }
}

/// Render a read-only display for a create-only field on the edit form.
///
/// Shows the current value as static text with no form control so the admin
/// can see it but cannot alter it (and it is never submitted to the server).
fn render_readonly_display(field: &AdminField, record: Option<&Value>) -> Html {
    // #1771: a `create_only` column reaches this instead of `render_form_widget`
    // on EDIT, so the mask has to be here too. Redacting in the renderer rather
    // than at the one call site keeps a future caller from reopening the hole.
    if ::autumn_web::confidential::is_confidential_column_name(field.name) {
        return html! {
            p class="form-static-value" style="margin: 0; padding: 0.375rem 0; color: var(--text-muted);" {
                span title="sealed for its owner" { "••••••••" }
            }
            small class="form-help" style="color: var(--text-muted);" {
                "This field cannot be changed after creation."
            }
        };
    }
    let value = record
        .and_then(|r| r.get(field.name))
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    html! {
        p class="form-static-value" style="margin: 0; padding: 0.375rem 0; color: var(--text-muted);" {
            (value)
        }
        small class="form-help" style="color: var(--text-muted);" {
            "This field cannot be changed after creation."
        }
    }
}

/// Render a form widget for a field.
///
/// `is_edit` is the CREATE-vs-EDIT signal, taken from the caller's `id`
/// (`None` on create) rather than inferred from `record.is_some()`: a
/// validation-failure redisplay on CREATE passes `Some(record)` (the
/// resubmitted values) with no `id`, which must still be treated as create
/// for the encrypted-field branch below (Codex review, PR #2422).
///
/// `raw_fields` names the fields (by `AdminField::name`) whose `record`
/// value is unvalidated form input straight from a failed submission —
/// e.g. text that failed `Json` parsing — rather than a genuinely typed
/// value from storage or a successful coercion. Only the `Json` branch
/// consults it, to skip the JSON-round-trip serialization and show the raw
/// text the admin typed instead (Codex review, PR #2422).
#[allow(clippy::too_many_lines)]
fn render_form_widget(
    field: &AdminField,
    record: Option<&Value>,
    is_edit: bool,
    raw_fields: &[&str],
) -> Html {
    // Encrypted columns (#805). On EDIT we must never reveal or overwrite the
    // stored ciphertext, so render a disabled, redacted control with no
    // `name`: the plaintext never reaches the HTML and a save never submits
    // (and thus never overwrites) it. On CREATE there is no stored secret to
    // protect and the generated `New*` DTO requires the value, so fall
    // through to a normal editable input that captures the initial plaintext
    // (the wrapper encrypts it on insert). The flag is per-field, so an
    // unrelated same-named plaintext column stays editable.
    // #1771: a confidential column is never editable from the admin, on create
    // or on edit: sealing needs the owner's key, which the server never holds.
    if ::autumn_web::confidential::is_confidential_column_name(field.name) {
        return html! {
            input type="text" class="form-input" value="••••••••" disabled
                title="Sealed for its owner — the server cannot read or write it";
        };
    }
    if field.encrypted && is_edit {
        return html! {
            input type="text" class="form-input" value="••••••••" disabled
                title="Encrypted at rest — managed outside the admin";
        };
    }
    // An encrypted field that reaches here is CREATE (the EDIT branch above
    // already returned). A create-validation-failure redisplay still passes
    // `Some(record)` with the admin's just-typed plaintext in it — never
    // echo that back into the response body; keep the control enabled and
    // submittable (unlike EDIT) but blank, so the admin retypes it rather
    // than the secret round-tripping through server-rendered HTML a second
    // time (Codex review, PR #2422).
    let current_value = if field.encrypted {
        Value::Null
    } else {
        record
            .and_then(|r| r.get(field.name))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let str_val = match &current_value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    };

    match &field.kind {
        AdminFieldKind::Text => html! {
            input type="text" class="form-input" name=(field.name) id=(field.name)
                value=(str_val)
                required[field.required];
        },
        AdminFieldKind::TextArea => html! {
            textarea class="form-input" name=(field.name) id=(field.name)
                required[field.required] {
                (str_val)
            }
        },
        AdminFieldKind::Integer => html! {
            input type="number" class="form-input" name=(field.name) id=(field.name)
                value=(str_val) step="1"
                required[field.required];
        },
        AdminFieldKind::Float => html! {
            input type="number" class="form-input" name=(field.name) id=(field.name)
                value=(str_val) step="any"
                required[field.required];
        },
        AdminFieldKind::Boolean => {
            let checked = matches!(current_value, Value::Bool(true));
            html! {
                input type="hidden" name=(field.name) value="false";
                input type="checkbox" name=(field.name) id=(field.name)
                    value="true" checked[checked]
                    style="width: auto;";
            }
        }
        AdminFieldKind::Date => {
            let v = normalize_date_input(&str_val);
            html! {
                input type="date" class="form-input" name=(field.name) id=(field.name)
                    value=(v)
                    required[field.required];
            }
        }
        AdminFieldKind::DateTime => {
            let v = normalize_datetime_local_input(&str_val);
            html! {
                input type="datetime-local" class="form-input" name=(field.name) id=(field.name)
                    value=(v)
                    required[field.required];
            }
        }
        AdminFieldKind::Select(options) => html! {
            select class="form-input" name=(field.name) id=(field.name)
                required[field.required] {
                option value="" { "— Select —" }
                @for opt in options {
                    option value=(opt.value)
                        selected[str_val == opt.value] {
                        (opt.label)
                    }
                }
            }
        },
        AdminFieldKind::Hidden => html! {
            input type="hidden" name=(field.name) value=(str_val);
        },
        AdminFieldKind::Password => html! {
            input type="password" class="form-input" name=(field.name) id=(field.name)
                placeholder="Leave blank to keep current"
                autocomplete="new-password";
        },
        AdminFieldKind::Json => {
            // `str_val` above unwraps a `Value::String` to its raw text (right
            // for Text/TextArea, where the stored value *is* plain text), but a
            // JSON textarea round-trips through `coerce_form_value`'s
            // `serde_json::from_str`, which needs JSON syntax back — a stored
            // top-level string like `"hello"` must render WITH its quotes, or a
            // pure no-op resave either fails to parse (`hello` isn't valid JSON)
            // or silently changes type (a stored string `"true"`/`"42"` reparses
            // as a bool/number).
            //
            // `current_value` collapses two different situations into the same
            // `Value::Null` — no `record` at all (CREATE: nothing to prefill,
            // must always render blank regardless of required-ness) and a
            // REQUIRED column's genuinely-stored JSON scalar `null` (EDIT: a
            // NOT NULL JSONB column can still hold `null` — it just can't be
            // SQL NULL — so blank would be wrong: it'd let the browser's
            // `required` attribute block saving any OTHER field without the
            // admin re-typing `null` by hand, and a programmatic blank
            // submission would coerce into the string `""` instead of
            // round-tripping back to `Value::Null`). So this reads `record`
            // directly instead of reusing `current_value`, matching only a
            // genuinely nullable-and-null EDIT to blank (Codex review finding
            // on #1341).
            // A field named in `raw_fields` holds the exact text the admin
            // typed, which failed to parse as JSON — show it verbatim so
            // they can see and fix the mistake, rather than round-tripping
            // it through `Value::to_string()` (which would wrap it in an
            // extra pair of quotes, turning `{broken` into the seemingly
            // valid JSON string `"{broken"` and risking a silent resave of
            // the wrong data — Codex review, PR #2422).
            let json_val = if raw_fields.contains(&field.name) || field.encrypted {
                // `field.encrypted`: this arm otherwise reads `record`
                // directly (see the #1341 comment above) rather than the
                // already-cleared `current_value`/`str_val`, which would
                // still leak an encrypted JSON field's submitted plaintext
                // on a create-failure redisplay (Codex review, PR #2422).
                // `str_val` is `""` here in both cases: it comes from
                // `current_value`, which is already forced to `Value::Null`
                // for every encrypted field above.
                str_val
            } else {
                match record.and_then(|r| r.get(field.name)) {
                    None => String::new(),
                    Some(Value::Null) if !field.required => String::new(),
                    Some(v) => v.to_string(),
                }
            };
            html! {
                textarea class="form-input" name=(field.name) id=(field.name)
                    style="font-family: monospace; min-height: 150px;"
                    required[field.required] {
                    (json_val)
                }
            }
        }
    }
}

/// Render pagination controls.
///
/// `search_enc` and `filters_enc` are expected to be already URL-encoded;
/// callers pass the raw form for rendering and the encoded form for link
/// building.
fn render_pagination(
    result: &ListResult,
    model_slug: &str,
    search_enc: &str,
    sort_by: Option<&str>,
    sort_dir: SortDirection,
    filters_enc: &str,
    prefix: &str,
) -> Html {
    let current = result.page.max(1);

    // The fixed portion of the query string — filters, sort, and search to
    // preserve across page clicks. The shared pager appends the `page` param.
    let query = {
        let mut s = String::new();
        if !search_enc.is_empty() {
            s.push_str("q=");
            s.push_str(search_enc);
        }
        if let Some(sort) = sort_by {
            if !s.is_empty() {
                s.push('&');
            }
            s.push_str("sort=");
            s.push_str(&url_encode(sort));
            s.push_str("&dir=");
            s.push_str(sort_dir.as_str());
        }
        if !filters_enc.is_empty() {
            // filters_enc is pre-encoded as `&filter.k=v&…`; merge it in.
            let trimmed = filters_enc.strip_prefix('&').unwrap_or(filters_enc);
            if !s.is_empty() {
                s.push('&');
            }
            s.push_str(trimmed);
        }
        s
    };

    let start = if result.total == 0 {
        0
    } else {
        result
            .per_page
            .saturating_mul(current.saturating_sub(1))
            .saturating_add(1)
    };
    let end = start
        .saturating_add(result.per_page)
        .saturating_sub(1)
        .min(result.total);

    let meta = page_meta(current, result.per_page, result.total, result.total_pages());
    let base = format!("{prefix}/{model_slug}");
    let opts = PagerOptions::new(&base)
        .query(&query)
        .window(1)
        .prev_label("← Prev")
        .next_label("Next →");

    html! {
        div class="pagination" {
            span {
                "Showing " (start) "–" (end) " of " (result.total)
            }
            (pagination_nav(&meta, &opts))
        }
    }
}

fn page_meta(page: u64, per_page: u64, total: u64, total_pages: u64) -> Page<()> {
    let to_u32 = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
    Page::from_raw(to_u32(page), to_u32(per_page), total, to_u32(total_pages))
}

// -- Version history pane ----------------------------------------------------

/// Render the version history pane for an opted-in model record.
///
/// Called by `GET /admin/{slug}/{id}/history`. Lists entries in
/// chronological order with actor, timestamp, and column-level diff.
#[allow(clippy::too_many_lines)]
pub fn model_history_page(
    chrome: &AdminChrome<'_>,
    model_slug: &str,
    model_name: &str,
    model_name_plural: &str,
    record_id_val: i64,
    history: &AdminHistoryPage,
) -> Html {
    let AdminChrome { prefix, .. } = *chrome;
    let record_display = format!("{model_name} #{record_id_val}");
    let history_page_href = |page: u64| {
        format!(
            "{prefix}/{model_slug}/{record_id_val}/history?page={page}&per_page={}",
            history.per_page
        )
    };
    let record_display = record_display.as_str();
    let content = html_lazy! {
        div class="breadcrumbs" {
            a href=(prefix) { "Admin" }
            span class="sep" { "›" }
            a href={ (prefix) "/" (model_slug) } { (model_name_plural) }
            span class="sep" { "›" }
            a href={ (prefix) "/" (model_slug) "/" (record_id_val) } { (record_display) }
            span class="sep" { "›" }
            span { "History" }
        }

        ({
            let header_action = html! { small { " " (history.total) " entries" } };
            let body = html! {
                @if history.entries.is_empty() {
                    p class="text-muted" style="padding:1rem" { "No history entries yet." }
                } @else {
                    table class="admin-table" {
                        thead {
                            tr {
                                th { "#" }
                                th { "Operation" }
                                th { "Actor" }
                                th { "Request ID" }
                                th { "Changes" }
                                th { "Recorded At" }
                            }
                        }
                        tbody {
                            @for entry in &history.entries {
                                tr {
                                    td { (entry.id) }
                                    td {
                                        span class={ "badge badge-" (entry.op) } { (entry.op) }
                                    }
                                    td { code { (entry.actor) } }
                                    td {
                                        @if let Some(ref req_id) = entry.request_id {
                                            code class="text-muted" { (req_id) }
                                        } @else {
                                            span class="text-muted" { "—" }
                                        }
                                    }
                                    td {
                                        @if entry.changes.is_empty() {
                                            span class="text-muted" { "no changes" }
                                        } @else {
                                            details {
                                                summary { (entry.changes.len()) " column(s)" }
                                                ul class="change-list" {
                                                    @for change in &entry.changes {
                                                        li {
                                                            @if let Some(col) = change.get("column").and_then(Value::as_str) {
                                                                code { (col) }
                                                            }
                                                            @if change.get("sensitive").and_then(Value::as_bool).unwrap_or(false) {
                                                                span class="badge-sensitive" { " [sensitive]" }
                                                            } @else {
                                                                " "
                                                                span class="text-muted" { "before: " }
                                                                @if let Some(before) = change.get("before") {
                                                                    code { (before) }
                                                                } @else {
                                                                    em { "null" }
                                                                }
                                                                " → "
                                                                span class="text-muted" { "after: " }
                                                                @if let Some(after) = change.get("after") {
                                                                    code { (after) }
                                                                } @else {
                                                                    em { "null" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    td {
                                        time datetime=(autumn_web::time::compat::rfc3339(entry.recorded_at)) {
                                            (entry.recorded_at.strftime("%Y-%m-%d %H:%M:%S UTC"))
                                        }
                                    }
                                }
                            }
                        }
                    }

                    @if history.total_pages() > 1 {
                        div class="pagination" {
                            @if history.page > 1 {
                                a href=(history_page_href(history.page - 1))
                                    class="btn btn-secondary btn-sm" { "← Prev" }
                            }
                            span { " Page " (history.page) " of " (history.total_pages()) " " }
                            @if history.has_next_page() {
                                a href=(history_page_href(history.page + 1))
                                    class="btn btn-secondary btn-sm" { "Next →" }
                            }
                        }
                    }
                }
            };
            card(&body, &CardConfig::new().title("Version History").header_action(header_action))
        })
    };
    // History pages carry no flash messages and no CSRF token.
    let chrome = AdminChrome {
        csrf_token: "",
        messages: &[],
        ..*chrome
    };
    admin_layout(&chrome, Some(model_slug), record_display, &content)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Default chrome for tests. Tests override single fields with `..`.
    fn test_chrome(registry: &AdminRegistry) -> AdminChrome<'_> {
        AdminChrome {
            registry,
            prefix: "/admin",
            actuator_prefix: "/actuator",
            csrf_token: "t",
            csrf_form_field: "_csrf",
            csrf_token_header: "X-CSRF-Token",
            messages: &[],
            show_config: false,
            impersonation: None,
            theme: autumn_web::ui::theme::Theme::System,
        }
    }

    // WCAG 1.4.3 (contrast minimum) relative-luminance / contrast-ratio
    // formulas, applied to the core token color pairs (`#RRGGBB` only).
    fn hex_channel(hex: &str, i: usize) -> f64 {
        f64::from(u8::from_str_radix(&hex[1 + i * 2..3 + i * 2], 16).unwrap()) / 255.0
    }

    fn relative_luminance(hex: &str) -> f64 {
        let f = |c: f64| {
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.0722f64.mul_add(
            f(hex_channel(hex, 2)),
            0.2126f64.mul_add(f(hex_channel(hex, 0)), 0.7152 * f(hex_channel(hex, 1))),
        )
    }

    fn contrast_ratio(a: &str, b: &str) -> f64 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
        (lighter + 0.05) / (darker + 0.05)
    }

    // Audited 2026-09-04 (Wayfinder). The core admin CRUD loop (list → create
    // → edit, the reason the plugin exists — every registered model routes
    // through it) removed `:focus`'s outline on every text/select/textarea/
    // date input and the list page's search box, replacing it with
    // `border-color` + `box-shadow` only. `box-shadow` (and often
    // `border-color`) is suppressed under forced-colors mode (Windows High
    // Contrast and equivalent OS/browser settings), so a keyboard user in
    // that mode tabbing through the create/edit form saw *no* focus
    // indicator at all on any field — a WCAG 2.4.7 (Focus Visible) failure,
    // and exactly the "style away focus outlines without an equal-or-better
    // replacement" anti-pattern this persona is instructed never to ship.
    // The framework already has a real convention for this everywhere else
    // (`crates/autumn-ui/src/widgets.css` uses `outline: 2px solid var(--primary);
    // outline-offset: 2px;` on 8 separate focus states, and this same file's
    // skip-link at line ~53 does too) — these two rules were the outliers.
    // Fix: restore that same outline (forced-colors mode renders any
    // non-`none` outline using the system's own focus color, so it can't be
    // silently stripped) alongside the existing border/box-shadow, which
    // keeps the current visual treatment in normal rendering.
    #[test]
    fn form_and_search_input_focus_keeps_a_visible_outline() {
        assert!(
            !ADMIN_CSS.contains("outline: none"),
            "a form/search input :focus rule dropped its outline with no \
             equal-or-better replacement — box-shadow/border-color alone are \
             stripped under forced-colors mode, leaving keyboard users with \
             no visible focus indicator: {ADMIN_CSS}"
        );
        for selector in [".form-input:focus", ".search-bar input:focus"] {
            let start = ADMIN_CSS
                .find(selector)
                .unwrap_or_else(|| panic!("missing `{selector}` rule in ADMIN_CSS"));
            let block_end = ADMIN_CSS[start..]
                .find('}')
                .map_or(ADMIN_CSS.len(), |i| start + i);
            let block = &ADMIN_CSS[start..block_end];
            assert!(
                block.contains("outline: 2px solid var(--primary)"),
                "`{selector}` must keep a visible outline: {block}"
            );
        }
    }

    // Audited 2026-09-02 (Wayfinder). Config page (100% of admin-plugin
    // deployments that register runtime-config keys) and every model list
    // page's boolean columns both rendered their status text straight from
    // `--warning`/`--success` on `--surface`: 3.19:1 and 3.77:1, both below
    // WCAG AA's 4.5:1 normal-text threshold (the raw tokens are calibrated
    // for the 3:1 large-text/border/icon uses they already had, not small
    // foreground text). `--warning-text`/`--success-text` are the same hue
    // darkened to the framework's existing flash-message foreground shade,
    // reused here rather than inventing a new color.
    //
    // Issue #3396: the admin embeds the core tokens, which have a dark
    // scheme. The same pairs must pass in both schemes.

    /// One side of the `light-dark()` value of core color token `name`.
    fn core_color(name: &str, dark: bool) -> String {
        let css = autumn_web::ui::tokens::TOKENS_CSS;
        let at = css
            .find(&format!("{name}: light-dark("))
            .unwrap_or_else(|| panic!("{name} is not a light-dark() core token"));
        let args = &css[at + name.len() + ": light-dark(".len()..];
        let args = &args[..args.find(')').unwrap()];
        let (light, dark_value) = args.split_once(',').unwrap();
        (if dark { dark_value } else { light }).trim().to_owned()
    }

    #[test]
    fn raw_warning_and_success_tokens_fail_wcag_aa_text_contrast_on_surface() {
        // Documents why `--warning`/`--success` may not be used directly as
        // small/normal foreground text — the defect `-text` variants fix.
        let surface = core_color("--surface", false);
        for token in ["--warning", "--success"] {
            assert!(
                contrast_ratio(&core_color(token, false), &surface) < 4.5,
                "if this now passes, {token} changed and the -text variant may be redundant"
            );
        }
    }

    #[test]
    fn text_safe_warning_and_success_tokens_meet_wcag_aa_contrast_on_surface() {
        for dark in [false, true] {
            let surface = core_color("--surface", dark);
            for token in ["--warning-text", "--success-text", "--text", "--text-muted"] {
                let ratio = contrast_ratio(&core_color(token, dark), &surface);
                assert!(
                    ratio >= 4.5,
                    "{token} on --surface (dark={dark}): {ratio:.2}"
                );
            }
            for (fg, bg) in [("--on-primary", "--primary"), ("--on-danger", "--danger")] {
                let ratio = contrast_ratio(&core_color(fg, dark), &core_color(bg, dark));
                assert!(ratio >= 4.5, "{fg} on {bg} (dark={dark}): {ratio:.2}");
            }
        }
    }

    /// Issue #3396: no private token copy. The layout embeds the core set.
    #[test]
    fn admin_layout_embeds_the_core_tokens() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(
            !manifest_dir.join("src/tokens.css").exists(),
            "delete the private copy; use autumn_web::ui::tokens::TOKENS_CSS"
        );
        let r = dummy_registry();
        let html = dashboard_page(&test_chrome(&r), &[]).into_string();
        assert!(
            html.contains(autumn_web::ui::tokens::TOKENS_CSS),
            "the admin layout must embed the core tokens"
        );
    }

    /// Issue #3396: the admin reads the app's theme cookie, so a user who
    /// picks Dark in the app also gets a dark admin.
    #[test]
    fn admin_layout_renders_the_stored_theme() {
        use autumn_web::ui::theme::Theme;
        let r = dummy_registry();
        let dark = dashboard_page(
            &AdminChrome {
                theme: Theme::Dark,
                ..test_chrome(&r)
            },
            &[],
        )
        .into_string();
        assert!(
            dark.contains(r#"<html lang="en" data-theme="dark">"#),
            "{dark}"
        );
        let system = dashboard_page(&test_chrome(&r), &[]).into_string();
        assert!(system.contains(r#"<html lang="en">"#), "{system}");
    }

    /// WCAG 1.4.11: a text input's border is its only boundary, so the admin
    /// inputs use the 3:1 `--control-border` token (#3396).
    #[test]
    fn admin_inputs_use_the_control_border() {
        for selector in [".form-input {", ".search-bar input {"] {
            let start = ADMIN_CSS.find(selector).unwrap();
            let end = start + ADMIN_CSS[start..].find('}').unwrap();
            assert!(
                ADMIN_CSS[start..end].contains("border: 1px solid var(--control-border);"),
                "{selector}"
            );
        }
    }

    /// A dark scheme makes `--primary` and `--danger` light. White text on
    /// them fails contrast, so a fill uses `--on-primary` / `--on-danger`.
    #[test]
    fn admin_css_has_no_white_text_on_a_token_fill() {
        for rule in ADMIN_CSS.split('}') {
            let white = ["color: #fff;", "color: white;"]
                .iter()
                .any(|w| rule.contains(w));
            let token_fill = rule
                .lines()
                .any(|l| l.trim().starts_with("background") && l.contains("var(--"));
            assert!(
                !(white && token_fill),
                "white text on a token fill:{rule}}}"
            );
        }
    }

    #[test]
    fn config_page_overridden_status_uses_text_safe_warning_token() {
        use autumn_web::runtime_config::{ConfigEntry, ConfigValue, ConfigValueType};

        let r = dummy_registry();
        let entries = vec![ConfigEntry {
            name: "rate_limit".to_owned(),
            value_type: ConfigValueType::Int,
            current: ConfigValue::Int(200),
            default: ConfigValue::Int(100),
            is_overridden: true,
            description: None,
        }];
        let html = config_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            &entries,
        )
        .into_string();
        assert!(
            html.contains("color: var(--warning-text)"),
            "overridden status must use the text-safe warning token, not raw --warning: {html}"
        );
        assert!(!html.contains("color: var(--warning);"), "{html}");
    }

    #[test]
    fn boolean_true_cell_uses_text_safe_success_token() {
        let record = serde_json::json!({ "active": true });
        let field = AdminField::new("active", AdminFieldKind::Boolean);
        let cell = render_cell_value(&record, &field).into_string();
        assert!(
            cell.contains("color: var(--success-text)"),
            "boolean-true cell must use the text-safe success token, not raw --success: {cell}"
        );
        assert!(!cell.contains("color: var(--success);"), "{cell}");
    }

    // A model with at-rest encrypted columns (#805): `ssn` is redacted by default;
    // `audit_note` opts into `admin_visible` (shown in read views). The per-field
    // flag on `AdminField` carries this — no global column-name lookup.

    #[test]
    fn encrypted_columns_are_redacted_in_admin_views() {
        let record = serde_json::json!({ "id": 1, "ssn": "123-45-6789" });
        let field = AdminField::new("ssn", AdminFieldKind::Text).encrypted();
        let cell = render_cell_value(&record, &field).into_string();
        let detail = render_detail_value(&record, &field).into_string();
        assert!(
            !cell.contains("123-45-6789"),
            "list cell must redact: {cell}"
        );
        assert!(
            !detail.contains("123-45-6789"),
            "detail must redact: {detail}"
        );
        assert!(cell.contains("••••••••"));
        assert!(detail.contains("••••••••"));
    }

    // #1771: a confidential column is registered process-wide, so the admin can
    // mask it by name on every surface. Registered here directly rather than
    // through a `#[model]`, which would need a database schema this crate has no
    // reason to carry.
    autumn_web::reexports::inventory::submit! {
        autumn_web::confidential::ConfidentialColumnDescriptor {
            model: "AdminSealedNote",
            table: "admin_sealed_notes",
            column: "admin_sealed_body",
            blind_index: ::core::option::Option::Some("admin_sealed_body_bidx"),
        }
    }

    /// The envelope and the token are masked in the list, the detail view and
    /// the editable control.
    #[test]
    fn confidential_columns_are_masked_across_admin_views() {
        let record = serde_json::json!({
            "id": 1,
            "admin_sealed_body": "z0BAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            "admin_sealed_body_bidx": "0123456789abcdef0123456789abcdef",
        });
        for name in ["admin_sealed_body", "admin_sealed_body_bidx"] {
            let field = AdminField::new(name, AdminFieldKind::Text);
            let value = record.get(name).and_then(Value::as_str).unwrap();
            for (what, rendered) in [
                (
                    "list cell",
                    render_cell_value(&record, &field).into_string(),
                ),
                ("detail", render_detail_value(&record, &field).into_string()),
                (
                    "form widget",
                    render_form_widget(&field, Some(&record), true, &[]).into_string(),
                ),
            ] {
                assert!(
                    !rendered.contains(value),
                    "{what} leaked `{name}`: {rendered}"
                );
                assert!(rendered.contains("••••••••"), "{what}: {rendered}");
            }
        }
    }

    /// A `create_only` column reaches `render_readonly_display` on EDIT instead
    /// of `render_form_widget`, so the mask has to live in the renderer.
    #[test]
    fn a_create_only_confidential_column_is_masked_on_the_edit_form() {
        let record = serde_json::json!({
            "id": 1,
            "admin_sealed_body": "z0BAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        });
        let field = AdminField::new("admin_sealed_body", AdminFieldKind::Text);
        let rendered = render_readonly_display(&field, Some(&record)).into_string();
        assert!(
            !rendered.contains("z0BAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            "the read-only display leaked the envelope: {rendered}"
        );
        assert!(rendered.contains("••••••••"), "{rendered}");
    }

    #[test]
    fn admin_visible_encrypted_column_renders_plaintext_in_views() {
        // The decrypted record (admin loads it through the model) is shown for
        // an `admin_visible` column in list/detail views.
        let record = serde_json::json!({ "id": 1, "audit_note": "visible-note" });
        let field = AdminField::new("audit_note", AdminFieldKind::Text).encrypted_visible();
        let cell = render_cell_value(&record, &field).into_string();
        let detail = render_detail_value(&record, &field).into_string();
        assert!(cell.contains("visible-note"), "admin_visible cell: {cell}");
        assert!(
            detail.contains("visible-note"),
            "admin_visible detail: {detail}"
        );
    }

    #[test]
    fn edit_form_never_prefills_encrypted_plaintext() {
        // Even an admin_visible column must not pre-fill its secret into the
        // editable form control.
        let record = serde_json::json!({ "ssn": "123-45-6789", "audit_note": "visible-note" });
        for field in [
            AdminField::new("ssn", AdminFieldKind::Text).encrypted(),
            AdminField::new("audit_note", AdminFieldKind::Text).encrypted_visible(),
        ] {
            let col = field.name;
            let form = render_form_widget(&field, Some(&record), true, &[]).into_string();
            assert!(
                !form.contains("123-45-6789") && !form.contains("visible-note"),
                "edit form must not pre-fill encrypted plaintext for {col}: {form}"
            );
            // The edit control is disabled and carries no `name`, so it is not
            // submitted (and cannot overwrite the stored ciphertext).
            assert!(form.contains("disabled"), "edit control disabled: {form}");
            assert!(
                !form.contains("name="),
                "edit control must not submit: {form}"
            );
        }
    }

    #[test]
    fn create_form_allows_setting_initial_encrypted_value() {
        // On CREATE (`record` is None) there is no stored secret to protect and the
        // New* DTO needs the value, so the encrypted field must be an editable,
        // submittable, empty input — otherwise the default "New" flow can't create
        // a record with a required encrypted column (#805).
        let field = AdminField::new("ssn", AdminFieldKind::Text).encrypted();
        let form = render_form_widget(&field, None, false, &[]).into_string();
        assert!(
            form.contains("name=\"ssn\""),
            "create control must submit the value: {form}"
        );
        assert!(
            !form.contains("disabled"),
            "create control editable: {form}"
        );
        assert!(
            !form.contains("••••••••"),
            "create control is an empty input, not the redaction mask: {form}"
        );
    }

    #[test]
    fn create_failure_redisplay_never_echoes_encrypted_plaintext() {
        // Codex review, PR #2422: a create-validation-failure redisplay
        // passes `Some(record)` holding the admin's just-typed values
        // (`is_edit` stays `false`, so this isn't the EDIT-only redacted
        // branch) — an encrypted field must still never echo that plaintext
        // back into the response, in any widget kind, including `Json`
        // (which has its own record lookup, separate from the shared
        // `current_value` guard, for the #1341 stored-null case).
        let record = serde_json::json!({
            "ssn": "123-45-6789",
            "secret_config": {"token": "sk-live-999"},
        });
        for field in [
            AdminField::new("ssn", AdminFieldKind::Text).encrypted(),
            AdminField::new("secret_config", AdminFieldKind::Json).encrypted(),
        ] {
            let name = field.name;
            let form = render_form_widget(&field, Some(&record), false, &[]).into_string();
            assert!(
                form.contains(&format!("name=\"{name}\"")),
                "create control must stay submittable for {name}: {form}"
            );
            assert!(
                !form.contains("123-45-6789") && !form.contains("sk-live-999"),
                "encrypted {name} must not echo the submitted plaintext on a create failure: {form}"
            );
        }
    }

    #[test]
    fn json_edit_form_prefills_a_stored_string_scalar_with_its_quotes() {
        // Issue #1341 review: a stored top-level JSON string like `"hello"`
        // must render WITH its quotes in the edit textarea. Without them, a
        // pure no-op resave either fails `coerce_form_value`'s JSON parse
        // (`hello` isn't valid JSON) or, worse, silently changes the value's
        // type (a stored `"true"`/`"42"` string would reparse as a bool/number).
        let field = AdminField::new("config", AdminFieldKind::Json);

        let record = serde_json::json!({ "config": "hello" });
        let form = render_form_widget(&field, Some(&record), true, &[]).into_string();
        assert!(
            form.contains("&quot;hello&quot;") || form.contains("\"hello\""),
            "stored JSON string must render with its quotes intact: {form}"
        );

        // A string that looks like another JSON literal must round-trip as
        // the SAME string, not silently become that other type.
        let record = serde_json::json!({ "config": "true" });
        let form = render_form_widget(&field, Some(&record), true, &[]).into_string();
        assert!(
            form.contains("&quot;true&quot;") || form.contains("\"true\""),
            "a stored JSON string \"true\" must not render as the bare word true: {form}"
        );

        // Object/array values were already correct — no regression.
        let record = serde_json::json!({ "config": {"a": 1} });
        let form = render_form_widget(&field, Some(&record), true, &[]).into_string();
        assert!(
            form.contains("{&quot;a&quot;:1}") || form.contains(r#"{"a":1}"#),
            "object values still render as JSON: {form}"
        );

        // A NULL value on an OPTIONAL field renders as a blank textarea,
        // matching the existing "blank means no value" convention.
        let optional_field = AdminField::new("config", AdminFieldKind::Json).optional();
        let record = serde_json::json!({ "config": null });
        let form = render_form_widget(&optional_field, Some(&record), true, &[]).into_string();
        assert!(
            !form.contains("null"),
            "an optional NULL json value should render blank, not the literal word null: {form}"
        );

        // A NULL value on a REQUIRED field is the legitimate JSON scalar
        // `null` (a NOT NULL JSONB column can still hold the JSON literal
        // `null` — it just can't be SQL NULL), not an absent value, and must
        // render as the literal text `null`. Rendering it blank would let the
        // browser's `required` attribute block saving any other field on the
        // record without the admin re-typing `null` by hand, and a
        // programmatic blank submission would coerce into `""` instead of
        // round-tripping back to `Value::Null` (Codex review finding on
        // #1341).
        let form = render_form_widget(&field, Some(&record), true, &[]).into_string();
        assert!(
            form.contains(">null<") || form.contains("null"),
            "a required NULL json value must render the literal `null`, not blank: {form}"
        );
    }

    #[test]
    fn json_create_form_starts_blank_even_when_required() {
        // Issue #1341 review follow-up: `record: None` means CREATE — there is
        // no stored value to prefill at all, which must NOT be conflated with
        // a required field's genuinely-stored `Value::Null` (tested above).
        // Both collapse to the same `current_value` if read through the
        // shared default, so the widget must distinguish "no record" from "a
        // null value in the record" directly.
        let field = AdminField::new("config", AdminFieldKind::Json);
        let form = render_form_widget(&field, None, false, &[]).into_string();
        assert!(
            !form.contains("null"),
            "a brand-new required json field on the CREATE form must start blank, \
             not prefilled with the literal word null: {form}"
        );
    }

    fn list_result(page: u64, per_page: u64, total: u64) -> crate::traits::ListResult {
        crate::traits::ListResult {
            total,
            per_page,
            page,
            records: vec![],
        }
    }

    #[test]
    fn render_pagination_shows_summary_and_nav() {
        let result = list_result(2, 10, 100);
        let html = render_pagination(
            &result,
            "users",
            "",
            None,
            crate::traits::SortDirection::Asc,
            "",
            "/admin",
        )
        .into_string();
        assert!(html.contains("Showing 11–20 of 100"), "{html}");
        assert!(html.contains("autumn-pager"), "{html}");
        // Page links target the model list path.
        assert!(html.contains("/admin/users?"), "{html}");
    }

    #[test]
    fn render_pagination_preserves_search_and_sort() {
        let result = list_result(5, 10, 200); // 20 pages
        let html = render_pagination(
            &result,
            "users",
            "foo",
            Some("name"),
            crate::traits::SortDirection::Asc,
            "",
            "/admin",
        )
        .into_string();
        // Every emitted page link must keep the active filter and sort.
        for (i, _) in html.match_indices("href=\"") {
            let rest = &html[i + 6..];
            let end = rest.find('"').unwrap_or(rest.len());
            let href = &rest[..end];
            assert!(href.contains("q=foo"), "missing q in {href}");
            assert!(href.contains("sort=name"), "missing sort in {href}");
        }
        // Middle page of a 20-page set must window with an ellipsis.
        assert!(html.contains('…'), "{html}");
    }

    #[test]
    fn render_pagination_marks_active_page() {
        let result = list_result(3, 10, 100);
        let html = render_pagination(
            &result,
            "users",
            "",
            None,
            crate::traits::SortDirection::Asc,
            "",
            "/admin",
        )
        .into_string();
        assert!(html.contains(r#"aria-current="page""#), "{html}");
    }

    #[test]
    fn truncate_display_ascii() {
        assert_eq!(truncate_display("hello", 10), "hello");
        assert_eq!(truncate_display("hello world!", 6), "hello…");
    }

    #[test]
    fn truncate_display_utf8_boundary_safe() {
        // 4 multi-byte chars, each 3 bytes. Byte slicing at 7 would panic.
        let s = "日本語日";
        assert_eq!(truncate_display(s, 3), "日本…");
        // Under the limit by char count, no truncation.
        assert_eq!(truncate_display(s, 10), s);
    }

    #[test]
    fn url_encode_handles_reserved_chars() {
        assert_eq!(url_encode("hello world"), "hello%20world");
        assert_eq!(url_encode("a&b=c"), "a%26b%3Dc");
        assert_eq!(url_encode("safe-._~"), "safe-._~");
    }

    #[test]
    fn url_encode_handles_utf8() {
        // "é" is 0xC3 0xA9 in UTF-8.
        assert_eq!(url_encode("é"), "%C3%A9");
    }

    #[test]
    fn normalize_datetime_local_accepts_expected_shape() {
        assert_eq!(
            normalize_datetime_local_input("2026-04-24T12:34"),
            "2026-04-24T12:34"
        );
    }

    #[test]
    fn normalize_datetime_local_strips_seconds() {
        assert_eq!(
            normalize_datetime_local_input("2026-04-24T12:34:56"),
            "2026-04-24T12:34"
        );
    }

    #[test]
    fn normalize_datetime_local_strips_rfc3339_zulu() {
        // The browser refuses the `Z` suffix; we emit UTC without offset.
        assert_eq!(
            normalize_datetime_local_input("2026-04-24T12:34:56Z"),
            "2026-04-24T12:34"
        );
    }

    #[test]
    fn normalize_datetime_local_preserves_wall_time_across_offsets() {
        // Regression: previously this used naive_utc() which shifted
        // 12:34+05:30 to 07:04 UTC. That mutated the value on a no-op
        // edit-save round trip. Now we preserve the local wall clock —
        // the offset is dropped, but 12:34 stays 12:34 so re-saving
        // produces the same logical timestamp.
        assert_eq!(
            normalize_datetime_local_input("2026-04-24T12:34:56+05:30"),
            "2026-04-24T12:34"
        );
        // Negative offset, end-of-day boundary — verify the date doesn't
        // flip either.
        assert_eq!(
            normalize_datetime_local_input("2026-04-24T23:30:00-04:00"),
            "2026-04-24T23:30"
        );
    }

    #[test]
    fn normalize_datetime_local_empty_stays_empty() {
        assert_eq!(normalize_datetime_local_input(""), "");
    }

    #[test]
    fn normalize_datetime_local_leaves_garbage_untouched() {
        // Better to show the raw value than silently blank the field.
        assert_eq!(normalize_datetime_local_input("not-a-date"), "not-a-date");
    }

    #[test]
    fn normalize_date_accepts_expected_shape() {
        assert_eq!(normalize_date_input("2026-04-24"), "2026-04-24");
    }

    #[test]
    fn normalize_date_extracts_from_rfc3339() {
        assert_eq!(normalize_date_input("2026-04-24T12:34:56Z"), "2026-04-24");
    }

    // ── End-to-end render checks (CSRF / XSS / actuator prefix wiring) ──

    fn dummy_registry() -> AdminRegistry {
        AdminRegistry::new()
    }

    #[test]
    fn history_page_pagination_preserves_per_page() {
        let r = dummy_registry();
        let history = AdminHistoryPage {
            entries: vec![crate::traits::AdminHistoryEntry {
                id: 1,
                actor: "system".to_owned(),
                op: "insert".to_owned(),
                request_id: None,
                changes: vec![],
                recorded_at: autumn_web::time::ambient_now(),
            }],
            total: 250,
            page: 2,
            per_page: 100,
        };

        let html = model_history_page(
            &AdminChrome {
                actuator_prefix: "/ops",
                ..test_chrome(&r)
            },
            "posts",
            "Post",
            "Posts",
            42,
            &history,
        )
        .into_string();

        assert!(
            html.contains("/admin/posts/42/history?page=1&amp;per_page=100"),
            "previous history page link must preserve per_page: {html}"
        );
        assert!(
            html.contains("/admin/posts/42/history?page=3&amp;per_page=100"),
            "next history page link must preserve per_page: {html}"
        );
    }

    #[test]
    fn dashboard_emits_csrf_meta_and_script() {
        let r = dummy_registry();
        let html = dashboard_page(
            &AdminChrome {
                actuator_prefix: "/ops",
                csrf_token: "tok-123",
                ..test_chrome(&r)
            },
            &[],
        )
        .into_string();
        assert!(
            html.contains(r#"<meta name="csrf-token" content="tok-123""#),
            "CSRF meta tag missing: {html}"
        );
        // Loaded through its content-hashed URL (`autumn-htmx-csrf.<hash>.js`).
        let csrf_src = format!(
            r#"src="{}""#,
            autumn_web::assets::asset_url("js/autumn-htmx-csrf.js")
        );
        assert!(
            html.contains(&csrf_src),
            "HTMX CSRF helper script not loaded: {html}"
        );
    }

    #[test]
    fn dashboard_uses_configured_actuator_prefix() {
        let r = dummy_registry();
        let html = dashboard_page(
            &AdminChrome {
                actuator_prefix: "/ops",
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            &[],
        )
        .into_string();
        assert!(
            html.contains(r#"href="/ops/ui""#),
            "sidebar link wrong: {html}"
        );
        assert!(
            html.contains(r#"hx-get="/ops/ui/metrics""#),
            "metrics polling URL wrong: {html}"
        );
        assert!(
            !html.contains("/actuator/"),
            "must not hardcode /actuator when prefix is /ops: {html}"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn jobs_page_renders_lists_actions_polling_and_csrf() {
        use autumn_web::job::{
            JobAdminPage, JobAdminRecord, JobAdminSnapshot, JobAdminStatus, JobScheduleSummary,
        };

        let r = dummy_registry();
        let snapshot = JobAdminSnapshot {
            enqueued: JobAdminPage::new(
                vec![JobAdminRecord {
                    id: "job-enqueued".into(),
                    name: "send_email".to_owned(),
                    queue: "default".to_owned(),
                    status: JobAdminStatus::Enqueued,
                    enqueued_at: Some("2026-05-07T10:00:00Z".to_owned()),
                    scheduled_for: None,
                    started_at: None,
                    finished_at: None,
                    attempt: 1,
                    max_attempts: 5,
                    last_error: None,
                    principal_id: Some("42".into()),
                    correlation_id: Some("req-123".to_owned()),
                    blocked_on_concurrency: false,
                }],
                1,
                1,
                25,
            ),
            scheduled: JobAdminPage::new(
                vec![JobAdminRecord {
                    id: "job-scheduled".into(),
                    name: "reminder".to_owned(),
                    queue: "default".to_owned(),
                    status: JobAdminStatus::Scheduled,
                    enqueued_at: Some("2026-05-07T10:00:00Z".to_owned()),
                    scheduled_for: Some("2026-05-08T10:00:00Z".to_owned()),
                    started_at: None,
                    finished_at: None,
                    attempt: 1,
                    max_attempts: 5,
                    last_error: None,
                    principal_id: None,
                    correlation_id: None,
                    blocked_on_concurrency: false,
                }],
                1,
                1,
                25,
            ),
            running: JobAdminPage::new(
                vec![JobAdminRecord {
                    id: "job-running".into(),
                    name: "reindex".to_owned(),
                    queue: "default".to_owned(),
                    status: JobAdminStatus::Running,
                    enqueued_at: Some("2026-05-07T10:01:00Z".to_owned()),
                    scheduled_for: None,
                    started_at: Some("2026-05-07T10:02:00Z".to_owned()),
                    finished_at: None,
                    attempt: 1,
                    max_attempts: 3,
                    last_error: None,
                    principal_id: None,
                    correlation_id: None,
                    blocked_on_concurrency: false,
                }],
                1,
                1,
                25,
            ),
            completed: JobAdminPage::new(
                vec![JobAdminRecord {
                    id: "job-complete".into(),
                    name: "digest".to_owned(),
                    queue: "default".to_owned(),
                    status: JobAdminStatus::Completed,
                    enqueued_at: Some("2026-05-07T09:00:00Z".to_owned()),
                    scheduled_for: None,
                    started_at: Some("2026-05-07T09:01:00Z".to_owned()),
                    finished_at: Some("2026-05-07T09:02:00Z".to_owned()),
                    attempt: 1,
                    max_attempts: 3,
                    last_error: None,
                    principal_id: None,
                    correlation_id: None,
                    blocked_on_concurrency: false,
                }],
                1,
                1,
                25,
            ),
            failed: JobAdminPage::new(
                vec![JobAdminRecord {
                    id: "job-failed".into(),
                    name: "send_email".to_owned(),
                    queue: "default".to_owned(),
                    status: JobAdminStatus::Failed,
                    enqueued_at: Some("2026-05-07T08:00:00Z".to_owned()),
                    scheduled_for: None,
                    started_at: Some("2026-05-07T08:01:00Z".to_owned()),
                    finished_at: Some("2026-05-07T08:02:00Z".to_owned()),
                    attempt: 5,
                    max_attempts: 5,
                    last_error: Some("smtp refused recipient".repeat(6)),
                    principal_id: Some("7".into()),
                    correlation_id: None,
                    blocked_on_concurrency: false,
                }],
                1,
                1,
                25,
            ),
            schedules: vec![JobScheduleSummary {
                name: "send-digest".to_owned(),
                schedule: "every 1h".to_owned(),
                next_run_at: None,
                last_run_status: Some("ok".to_owned()),
            }],
            bounded_history_limit: 1_000,
        };

        let html = jobs_page(
            &AdminChrome {
                csrf_token: "tok-job",
                csrf_form_field: "authenticity_token",
                ..test_chrome(&r)
            },
            &snapshot,
        )
        .into_string();
        assert!(html.contains("Jobs"));
        assert!(html.contains("Enqueued"));
        assert!(html.contains("Running"));
        assert!(html.contains("Completed (last 24h)"));
        assert!(html.contains("Failed (last 7d)"));
        assert!(html.contains("send_email"));
        assert!(html.contains("req-123"));
        assert!(html.contains(r#"action="/admin/jobs/job-failed/retry""#));
        assert!(html.contains(r#"action="/admin/jobs/job-failed/discard""#));
        assert!(html.contains(r#"action="/admin/jobs/job-enqueued/cancel""#));
        // Scheduled (delayed) jobs render their own list, show the due time, and
        // can be canceled before they run.
        assert!(html.contains("Scheduled"));
        assert!(html.contains("due 2026-05-08T10:00:00Z"));
        assert!(html.contains(r#"action="/admin/jobs/job-scheduled/cancel""#));
        assert!(html.contains(r#"name="authenticity_token" value="tok-job""#));
        assert!(!html.contains(r#"name="_csrf" value="tok-job""#));
        assert!(html.contains(r#"hx-get="/admin/jobs/counters""#));
        assert!(html.contains(r#"hx-trigger="load, every 2s""#));
        assert!(html.contains("send-digest"));
    }

    /// The parked-row marker is small foreground text on `--surface`, so it
    /// must use the text-safe token, not raw `--warning` (3.19:1, below
    /// WCAG AA). The rule lives in `ADMIN_CSS`, so assert the rule body —
    /// `job_row_flags_a_concurrency_parked_job` only sees the phrase.
    #[test]
    fn job_blocked_marker_uses_the_text_safe_warning_token() {
        let start = ADMIN_CSS
            .find(".job-blocked")
            .expect("missing `.job-blocked` rule in ADMIN_CSS");
        let block_end = ADMIN_CSS[start..]
            .find('}')
            .map_or(ADMIN_CSS.len(), |i| start + i);
        let block = &ADMIN_CSS[start..block_end];
        assert!(
            block.contains("color: var(--warning-text)"),
            "`.job-blocked` must use --warning-text: {block}"
        );
        assert!(
            !block.contains("var(--warning)"),
            "raw --warning fails WCAG AA as normal text on --surface: {block}"
        );
    }

    /// #1186: the Redis enqueued tab lists concurrency-parked jobs, so a row
    /// must say whether it is waiting on a slot or ready to claim.
    #[test]
    fn job_row_flags_a_concurrency_parked_job() {
        use autumn_web::job::{JobAdminRecord, JobAdminStatus};

        let mut record = JobAdminRecord {
            id: "job-parked".into(),
            name: "recalculate".to_owned(),
            queue: "default".to_owned(),
            status: JobAdminStatus::Enqueued,
            enqueued_at: Some("2026-05-07T10:00:00Z".to_owned()),
            scheduled_for: None,
            started_at: None,
            finished_at: None,
            attempt: 1,
            max_attempts: 5,
            last_error: None,
            principal_id: None,
            correlation_id: None,
            blocked_on_concurrency: true,
        };

        let parked = job_row(&record, "tok", "authenticity_token", "/admin").into_string();
        assert!(
            parked.contains("waiting on a concurrency slot"),
            "parked row must be annotated: {parked}"
        );
        // A parked job has not started, so the operator can still cancel it.
        assert!(
            parked.contains(r#"action="/admin/jobs/job-parked/cancel""#),
            "parked row must keep its Cancel action: {parked}"
        );

        record.blocked_on_concurrency = false;
        let ready = job_row(&record, "tok", "authenticity_token", "/admin").into_string();
        assert!(
            !ready.contains("waiting on a concurrency slot"),
            "a ready row must not be annotated: {ready}"
        );
    }

    #[test]
    fn jobs_counters_fragment_preserves_polling_after_outer_swap() {
        use autumn_web::job::JobAdminSnapshot;

        let html = jobs_counters(&JobAdminSnapshot::empty(), "/admin").into_string();
        assert!(html.contains(r#"id="jobs-counters""#));
        assert!(html.contains(r#"hx-get="/admin/jobs/counters""#));
        assert!(html.contains(r#"hx-trigger="load, every 2s""#));
        assert!(html.contains(r#"hx-swap="outerHTML""#));
    }

    #[test]
    fn form_page_renders_hidden_csrf_input() {
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let html = model_form_page(
            &AdminChrome {
                csrf_token: "tok-xyz",
                csrf_form_field: "authenticity_token",
                ..test_chrome(&r)
            },
            &ModelFormView {
                model_slug: "widgets",
                model_name: "Widget",
                model_name_plural: "Widgets",
                fields: &fields,
                record: None,
                id: None,
                raw_fields: &[],
            },
        )
        .into_string();
        assert!(
            html.contains(r#"<input type="hidden" name="authenticity_token" value="tok-xyz""#),
            "custom CSRF hidden field missing: {html}"
        );
        assert!(!html.contains(r#"name="_csrf" value="tok-xyz""#));
    }

    #[test]
    fn form_page_normalizes_datetime_for_browser_input() {
        let r = dummy_registry();
        let fields = vec![AdminField::new("created_at", AdminFieldKind::DateTime)];
        // RFC 3339 with `Z` — would render as empty without normalization.
        let record = serde_json::json!({"id": 1, "created_at": "2026-04-24T12:34:56Z"});
        let html = model_form_page(
            &test_chrome(&r),
            &ModelFormView {
                model_slug: "widgets",
                model_name: "Widget",
                model_name_plural: "Widgets",
                fields: &fields,
                record: Some(&record),
                id: Some(1),
                raw_fields: &[],
            },
        )
        .into_string();
        assert!(
            html.contains(r#"value="2026-04-24T12:34""#),
            "datetime-local input should carry browser-friendly value: {html}"
        );
        assert!(
            !html.contains(r#"value="2026-04-24T12:34:56Z""#),
            "raw RFC3339 must not reach datetime-local input: {html}"
        );
    }

    #[test]
    fn form_page_action_uses_path_id_not_payload_id() {
        // Regression: mutation target must come from the URL path, not the
        // record payload. Payload says id=99, path says 42 — form posts to 42.
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let record = serde_json::json!({"id": 99, "name": "x"});
        let html = model_form_page(
            &test_chrome(&r),
            &ModelFormView {
                model_slug: "widgets",
                model_name: "Widget",
                model_name_plural: "Widgets",
                fields: &fields,
                record: Some(&record),
                id: Some(42),
                raw_fields: &[],
            },
        )
        .into_string();
        assert!(
            html.contains(r#"action="/admin/widgets/42""#),
            "form action should use path-based id 42, not payload id 99: {html}"
        );
        assert!(
            !html.contains(r#"action="/admin/widgets/99""#),
            "payload-derived id must not appear in form action: {html}"
        );
    }

    #[test]
    fn detail_page_edit_delete_links_use_path_id() {
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let record = serde_json::json!({"id": 99, "name": "x"});
        let html = model_detail_page(
            &test_chrome(&r),
            &ModelDetailView {
                model_slug: "widgets",
                model_name: "Widget",
                model_name_plural: "Widgets",
                fields: &fields,
                record: &record,
                record_display: "#42",
                id: 42,
                has_history: false,
            },
        )
        .into_string();
        assert!(
            html.contains(r#"href="/admin/widgets/42/edit""#),
            "Edit link must use path id 42: {html}"
        );
        assert!(
            html.contains(r#"<form action="/admin/widgets/42" method="post""#),
            "Delete confirm form must target path id 42: {html}"
        );
        assert!(
            !html.contains("widgets/99"),
            "payload id 99 must not route mutations: {html}"
        );
        // The delete button is now rendered via confirm_action (a server-rendered
        // <dialog>), so a no-JS form submission also works: POST + _method=DELETE + CSRF.
        assert!(
            html.contains(r#"name="_method" value="DELETE""#),
            "Delete form must carry a _method override: {html}"
        );
        assert!(
            html.contains(r#"name="_csrf" value="t""#),
            "Delete form must carry the CSRF token: {html}"
        );
    }

    #[test]
    fn detail_page_delete_uses_confirm_dialog_not_hx_confirm() {
        // Issue #1233: the admin delete confirmation must be a server-rendered,
        // testable <dialog> (autumn_web::widgets::confirm_action), not the
        // native window.confirm() reached via hx-confirm.
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let record = serde_json::json!({"id": 42, "name": "x"});
        let html = model_detail_page(
            &test_chrome(&r),
            &ModelDetailView {
                model_slug: "widgets",
                model_name: "Widget",
                model_name_plural: "Widgets",
                fields: &fields,
                record: &record,
                record_display: "#42",
                id: 42,
                has_history: false,
            },
        )
        .into_string();
        assert!(!html.contains("hx-confirm"), "{html}");
        assert!(!html.contains("hx-delete"), "{html}");
        assert!(html.contains("<dialog"), "{html}");
        assert!(html.contains(r#"aria-modal="true""#), "{html}");
        assert!(
            html.contains("Widget"),
            "confirm dialog title should mention the model name: {html}"
        );
        // The trigger button opens the dialog via the native invoker
        // commands (with a JS-fallback data attribute) rather than hx-delete.
        assert!(html.contains(r#"command="show-modal""#), "{html}");
        assert!(html.contains("data-modal-open"), "{html}");
    }

    #[test]
    fn detail_page_delete_button_honors_custom_csrf_form_field() {
        // Regression: the delete button must emit the CSRF hidden input
        // under the app's configured field name, not a hardcoded "_csrf" —
        // otherwise a no-JS form submission fails CSRF validation whenever
        // security.csrf.form_field is customized.
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let record = serde_json::json!({"id": 42, "name": "x"});
        let html = model_detail_page(
            &AdminChrome {
                csrf_form_field: "authenticity_token",
                ..test_chrome(&r)
            },
            &ModelDetailView {
                model_slug: "widgets",
                model_name: "Widget",
                model_name_plural: "Widgets",
                fields: &fields,
                record: &record,
                record_display: "#42",
                id: 42,
                has_history: false,
            },
        )
        .into_string();
        assert!(
            html.contains(r#"name="authenticity_token" value="t""#),
            "Delete form must use the configured CSRF field name: {html}"
        );
        assert!(
            !html.contains(r#"name="_csrf""#),
            "Delete form must not fall back to the default CSRF field name: {html}"
        );
    }

    #[test]
    fn detail_view_escapes_malicious_json() {
        let r = dummy_registry();
        let fields = vec![AdminField::new("meta", AdminFieldKind::Json)];
        // Pretty-printed JSON of a nested object contains attacker-controlled
        // angle brackets. Pre-fix this rendered as live HTML.
        let record = serde_json::json!({
            "id": 1,
            "meta": {"xss": "<script>alert(1)</script>"},
        });
        let html = model_detail_page(
            &test_chrome(&r),
            &ModelDetailView {
                model_slug: "widgets",
                model_name: "Widget",
                model_name_plural: "Widgets",
                fields: &fields,
                record: &record,
                record_display: "#1",
                id: 1,
                has_history: false,
            },
        )
        .into_string();
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "raw <script> must be escaped: {html}"
        );
        assert!(
            html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "escaped form expected: {html}"
        );
    }

    #[test]
    fn layout_loads_external_admin_js_not_inline() {
        // The layout must NOT ship an inline <script>{js}</script> block —
        // that would be blocked by the default CSP (`script-src 'self'`).
        // Instead it must load the plugin-owned asset at its fingerprinted
        // `/static/_plugins/autumn-admin/admin.<hash>.js` URL.
        let r = dummy_registry();
        let html = dashboard_page(&test_chrome(&r), &[]).into_string();
        let asset = crate::routes::ASSETS
            .get("admin.js")
            .expect("admin.js is in the bundle");
        let expected = format!(r#"src="{}""#, asset.url());
        assert!(
            html.contains(&expected),
            "admin.js must be referenced as an external script at {expected}: {html}"
        );
        // The URL must be content-fingerprinted so immutable caching is safe,
        // and carry SRI so a stale or tampered copy is refused.
        assert!(
            asset
                .url()
                .starts_with("/static/_plugins/autumn-admin/admin.")
                && asset.url().rsplit('.').next() == Some("js")
                && asset.url() != asset.plain_url(),
            "admin.js URL should be fingerprinted (admin.<hash>.js): {}",
            asset.url()
        );
        assert!(
            html.contains(&format!(r#"integrity="{}""#, asset.integrity())),
            "admin.js tag should carry its SRI hash: {html}"
        );
        assert!(
            !html.contains(r#"src="/static/_plugins/autumn-admin/admin.js""#),
            "unfingerprinted URL would invalidate immutable caching: {html}"
        );
        // No inline onclick on the select-all checkbox either — it's
        // wired via event delegation in admin.js now.
        assert!(
            !html.contains("onclick=\""),
            "no inline event handlers allowed under default CSP: {html}"
        );
    }

    #[test]
    fn list_page_hides_hidden_fields_even_if_list_display_true() {
        use crate::traits::ListResult;
        let r = dummy_registry();
        // Hidden contract: shown in detail, not in list. Even with
        // list_display=true (the default), the column must not appear.
        let fields = vec![
            AdminField::new("name", AdminFieldKind::Text),
            AdminField::new("internal_token", AdminFieldKind::Hidden),
        ];
        let result = ListResult {
            records: vec![serde_json::json!({
                "id": 1,
                "name": "alice",
                "internal_token": "INT-9999",
            })],
            total: 1,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &test_chrome(&r),
            &ModelListView {
                model_slug: "users",
                model_name_plural: "Users",
                fields: &fields,
                actions: &[],
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &[],
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        assert!(
            !html.contains("INT-9999"),
            "hidden field value must not surface in list view: {html}"
        );
        assert!(
            !html.contains("internal_token") && !html.contains("Internal Token"),
            "hidden field column header must not appear: {html}"
        );
    }

    #[test]
    fn list_page_hides_password_fields_even_if_list_display_true() {
        use crate::traits::ListResult;
        let r = dummy_registry();
        // A model that (incorrectly) marks a password field list_display=true.
        // The admin plugin must drop it from the index table anyway.
        let fields = vec![
            AdminField::new("name", AdminFieldKind::Text),
            AdminField::new("password_hash", AdminFieldKind::Password),
        ];
        let result = ListResult {
            records: vec![serde_json::json!({
                "id": 1,
                "name": "alice",
                "password_hash": "$argon2id$leaked",
            })],
            total: 1,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &test_chrome(&r),
            &ModelListView {
                model_slug: "users",
                model_name_plural: "Users",
                fields: &fields,
                actions: &[],
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &[],
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        assert!(
            !html.contains("$argon2id$leaked"),
            "raw password hash must not appear in list view: {html}"
        );
        assert!(
            !html.contains("password_hash"),
            "password column must not have a header in list view: {html}"
        );
    }

    #[test]
    fn list_page_handles_records_without_numeric_id() {
        // A model that returns a row whose `id` is missing (or non-numeric)
        // must not render `/admin/widgets/0` action links — those would
        // route mutations to the wrong row. Show "no id" instead.
        use crate::traits::ListResult;
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let result = ListResult {
            records: vec![
                serde_json::json!({"id": 7, "name": "with id"}),
                serde_json::json!({"name": "no id"}),
            ],
            total: 2,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &test_chrome(&r),
            &ModelListView {
                model_slug: "widgets",
                model_name_plural: "Widgets",
                fields: &fields,
                actions: &[],
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &[],
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        // Row with id renders working links and a checkbox.
        assert!(
            html.contains(r#"href="/admin/widgets/7""#),
            "row with id should have working View link: {html}"
        );
        // Row without id shows the placeholder, never `/0` links.
        assert!(
            html.contains(r#"<span style="color: var(--text-muted); font-size: 0.75rem;">no id"#)
                || html.contains("no id</span>"),
            "row without id should show 'no id' placeholder: {html}"
        );
        assert!(
            !html.contains("/admin/widgets/0"),
            "must not generate /0 links for rows missing id: {html}"
        );
    }

    #[test]
    fn list_page_carries_filters_into_sort_and_pagination_links() {
        // Active filter must round-trip through every navigation URL the
        // list view generates — sort header links AND pagination links.
        // Otherwise a user with `?filter.status=active` who clicks a
        // column header silently reverts to unfiltered results.
        use crate::traits::ListResult;
        let r = dummy_registry();
        let mut name = AdminField::new("name", AdminFieldKind::Text);
        name.sortable = true;
        let fields = vec![name];
        // 60 records over per_page=25 → 3 pages, so pagination renders.
        let result = ListResult {
            records: vec![serde_json::json!({"id": 1, "name": "alice"})],
            total: 60,
            page: 1,
            per_page: 25,
        };
        let active_filters = vec![
            ("status".to_owned(), "active".to_owned()),
            ("tier".to_owned(), "premium".to_owned()),
        ];
        let html = model_list_page(
            &test_chrome(&r),
            &ModelListView {
                model_slug: "users",
                model_name_plural: "Users",
                fields: &fields,
                actions: &[],
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &active_filters,
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        // Sort header link carries both filters.
        assert!(
            html.contains("filter.status=active"),
            "sort link must preserve filter.status: {html}"
        );
        assert!(
            html.contains("filter.tier=premium"),
            "sort link must preserve filter.tier: {html}"
        );
        // Pagination link to page 2 carries both filters too.
        assert!(
            html.contains("page=2") && html.contains("filter.status=active"),
            "pagination link must preserve filter.status: {html}"
        );
    }

    #[test]
    fn search_form_carries_filters_as_hidden_inputs() {
        // Regression: search submit (method=get) drops anything not in
        // the form. Active filters must round-trip via hidden inputs so
        // typing a search query doesn't reset the dataset.
        use crate::traits::ListResult;
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let result = ListResult {
            records: vec![],
            total: 0,
            page: 1,
            per_page: 25,
        };
        let active_filters = vec![
            ("status".to_owned(), "active".to_owned()),
            ("tier".to_owned(), "premium".to_owned()),
        ];
        let html = model_list_page(
            &test_chrome(&r),
            &ModelListView {
                model_slug: "users",
                model_name_plural: "Users",
                fields: &fields,
                actions: &[],
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &active_filters,
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        assert!(
            html.contains(r#"<input type="hidden" name="filter.status" value="active""#),
            "search form should preserve filter.status: {html}"
        );
        assert!(
            html.contains(r#"<input type="hidden" name="filter.tier" value="premium""#),
            "search form should preserve filter.tier: {html}"
        );
        // Live-search must include the hidden filter inputs in the
        // HTMX request, otherwise typing in the search box silently
        // resets to unfiltered results. `hx-include="closest form"`
        // pulls every form input (including the filter hiddens) into
        // the request, matching the full-form GET-submit behaviour.
        assert!(
            html.contains(r#"hx-include="closest form""#),
            "search input must hx-include the form so live-search carries filters: {html}"
        );
    }

    #[test]
    fn list_page_url_encodes_filter_values() {
        // Filter values containing reserved chars must be percent-encoded
        // so they round-trip through the URL parser cleanly.
        use crate::traits::ListResult;
        let r = dummy_registry();
        let mut name = AdminField::new("name", AdminFieldKind::Text);
        name.sortable = true;
        let fields = vec![name];
        let result = ListResult {
            records: vec![],
            total: 0,
            page: 1,
            per_page: 25,
        };
        let active_filters = vec![("q".to_owned(), "a&b=c".to_owned())];
        let html = model_list_page(
            &test_chrome(&r),
            &ModelListView {
                model_slug: "users",
                model_name_plural: "Users",
                fields: &fields,
                actions: &[],
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &active_filters,
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        assert!(
            html.contains("filter.q=a%26b%3Dc"),
            "filter values must be percent-encoded in generated links: {html}"
        );
    }

    /// The rows are written straight into the page, so a full page of records
    /// neither changes a cell nor outgrows the buffer the layout starts with.
    #[test]
    fn list_page_writes_every_kind_of_cell_into_one_buffer() {
        use crate::traits::ListResult;
        let r = dummy_registry();
        let fields: Vec<_> = ["name", "count", "active", "note", "extra"]
            .map(|name| AdminField::new(name, AdminFieldKind::Text))
            .into();
        let result = ListResult {
            records: (1..=25)
                .map(|id| {
                    serde_json::json!({
                        "id": id,
                        "name": "Smith & <b>Sons</b>",
                        "count": 42,
                        "active": id % 2 == 0,
                        "note": "é".repeat(81),
                        "extra": null,
                    })
                })
                .collect(),
            total: 25,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &test_chrome(&r),
            &ModelListView {
                model_slug: "widgets",
                model_name_plural: "Widgets",
                fields: &fields,
                actions: &[],
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &[],
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        for (cell, times) in [
            (
                "<td>Smith &amp; &lt;b&gt;Sons&lt;/b&gt;</td>".to_owned(),
                25,
            ),
            ("<td>42</td>".to_owned(), 25),
            (
                r#"<td><span style="color: var(--success-text);">✓</span></td>"#.to_owned(),
                12,
            ),
            (
                r#"<td><span style="color: var(--text-muted);">✗</span></td>"#.to_owned(),
                13,
            ),
            (format!("<td>{}…</td>", "é".repeat(79)), 25),
            (
                r#"<td><span style="color: var(--text-muted);">—</span></td>"#.to_owned(),
                25,
            ),
        ] {
            assert_eq!(html.matches(&cell).count(), times, "{cell} in {html}");
        }
        assert_eq!(html.capacity(), PAGE_BUFFER, "the page's buffer regrew");
    }

    #[test]
    fn list_page_renders_bulk_action_form() {
        use crate::traits::{ActionStyle, ListResult};
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let actions = vec![
            AdminAction {
                name: "delete",
                label: "Delete selected".to_owned(),
                style: ActionStyle::Danger,
                confirm: true,
            },
            AdminAction {
                name: "archive",
                label: "Archive".to_owned(),
                style: ActionStyle::Default,
                confirm: false,
            },
        ];
        let result = ListResult {
            records: vec![serde_json::json!({"id": 1, "name": "x"})],
            total: 1,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &AdminChrome {
                csrf_token: "tok",
                csrf_form_field: "admin_csrf",
                ..test_chrome(&r)
            },
            &ModelListView {
                model_slug: "widgets",
                model_name_plural: "Widgets",
                fields: &fields,
                actions: &actions,
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &[],
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        // Form posts to the bulk-action endpoint with the CSRF token.
        assert!(
            html.contains(r#"action="/admin/widgets/actions""#),
            "list view must wrap table in a form posting to /actions: {html}"
        );
        assert!(
            html.contains(r#"name="admin_csrf" value="tok""#),
            "configured CSRF token field must be in the bulk-action form: {html}"
        );
        assert!(!html.contains(r#"name="_csrf" value="tok""#));
        // Both action options appear, with the dangerous one tagged for
        // client-side confirm.
        assert!(html.contains(r#"value="delete""#));
        assert!(html.contains(r#"value="archive""#));
        assert!(
            html.contains(r#"data-confirm="1""#),
            "destructive action should set data-confirm: {html}"
        );
        // Issue #1233: a shared confirm <dialog> is rendered because at
        // least one action (delete) requires confirmation. admin.js
        // intercepts the bulk submit and shows this dialog instead of
        // calling window.confirm().
        assert!(
            html.contains(r#"<dialog id="admin-bulk-confirm""#),
            "list view with a confirm-requiring action must render the bulk confirm dialog: {html}"
        );
        assert!(html.contains("data-bulk-confirm-detail"), "{html}");
        // Regression: "data-bulk-confirm" is a substring of
        // "data-bulk-confirm-detail", so a plain `.contains("data-bulk-confirm")`
        // would pass even if the Confirm button's own attribute were removed.
        // Require an occurrence NOT immediately followed by `-` (i.e. not part
        // of `-detail`) so this actually verifies the button's bare attribute.
        assert!(
            html.match_indices("data-bulk-confirm")
                .any(|(i, m)| html.as_bytes().get(i + m.len()) != Some(&b'-')),
            "confirm button must carry a standalone data-bulk-confirm attribute: {html}"
        );
        assert!(!html.contains("window.confirm"), "{html}");
    }

    #[test]
    fn list_page_skips_bulk_confirm_dialog_when_no_action_requires_confirm() {
        use crate::traits::{ActionStyle, ListResult};
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let actions = vec![AdminAction {
            name: "archive",
            label: "Archive".to_owned(),
            style: ActionStyle::Default,
            confirm: false,
        }];
        let result = ListResult {
            records: vec![serde_json::json!({"id": 1, "name": "x"})],
            total: 1,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &AdminChrome {
                csrf_token: "tok",
                csrf_form_field: "admin_csrf",
                ..test_chrome(&r)
            },
            &ModelListView {
                model_slug: "widgets",
                model_name_plural: "Widgets",
                fields: &fields,
                actions: &actions,
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &[],
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        assert!(
            !html.contains("admin-bulk-confirm"),
            "no action requires confirmation, so no dialog should render: {html}"
        );
    }

    #[test]
    fn list_page_skips_action_bar_when_no_actions_declared() {
        use crate::traits::ListResult;
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let result = ListResult {
            records: vec![],
            total: 0,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &test_chrome(&r),
            &ModelListView {
model_slug: "widgets",
model_name_plural: "Widgets",
fields: &fields,
actions: &[],
result: // no actions
            &result,
search_query: "",
sort_by: None,
sort_dir: SortDirection::Asc,
filters: &[],
supports_csv_export: false,
supports_csv_import: false,
},
        )
        .into_string();
        assert!(
            !html.contains("class=\"action-bar\""),
            "no action-bar should render when actions is empty: {html}"
        );
    }

    #[test]
    fn list_page_omits_sort_link_for_unsortable_fields() {
        use crate::traits::ListResult;
        let r = dummy_registry();
        // One sortable, one non-sortable.
        let mut computed = AdminField::new("computed", AdminFieldKind::Text).label("Computed");
        computed.sortable = false;
        let fields = vec![AdminField::new("name", AdminFieldKind::Text), computed];
        let result = ListResult {
            records: vec![],
            total: 0,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            &ModelListView {
                model_slug: "widgets",
                model_name_plural: "Widgets",
                fields: &fields,
                actions: &[],
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &[],
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        // Sortable field gets a sort link.
        assert!(
            html.contains(r#"href="/admin/widgets?sort=name"#),
            "sortable field should have a sort link: {html}"
        );
        // Non-sortable field must NOT get a sort link.
        assert!(
            !html.contains("sort=computed"),
            "non-sortable field must not emit a sort link: {html}"
        );
        // But its label is still rendered.
        assert!(
            html.contains("Computed"),
            "label should still render: {html}"
        );
    }

    #[test]
    fn list_page_shows_csv_download_link_when_export_enabled() {
        use crate::traits::ListResult;
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let result = ListResult {
            records: vec![],
            total: 0,
            page: 1,
            per_page: 25,
        };
        // supports_csv_export = true, supports_csv_import = false
        let html = model_list_page(
            &AdminChrome {
impersonation: // supports_csv_import
            None,
..test_chrome(&r)
},
            &ModelListView {
model_slug: "widgets",
model_name_plural: "Widgets",
fields: &fields,
actions: &[],
result: &result,
search_query: "",
sort_by: None,
sort_dir: SortDirection::Asc,
filters: &[],
supports_csv_export: // show_config
            true,
supports_csv_import: // supports_csv_export
            false,
},
        )
        .into_string();
        assert!(
            html.contains(r#"href="/admin/widgets/export.csv""#),
            "Download CSV link must appear when supports_csv_export=true: {html}"
        );
        assert!(
            !html.contains("/import"),
            "Import CSV link must not appear when supports_csv_import=false: {html}"
        );
    }

    #[test]
    fn list_page_shows_import_link_when_import_enabled() {
        use crate::traits::ListResult;
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let result = ListResult {
            records: vec![],
            total: 0,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &AdminChrome {
impersonation: // supports_csv_import
            None,
..test_chrome(&r)
},
            &ModelListView {
model_slug: "widgets",
model_name_plural: "Widgets",
fields: &fields,
actions: &[],
result: &result,
search_query: "",
sort_by: None,
sort_dir: SortDirection::Asc,
filters: &[],
supports_csv_export: // show_config
            false,
supports_csv_import: // supports_csv_export
            true,
},
        )
        .into_string();
        assert!(
            html.contains(r#"href="/admin/widgets/import""#),
            "Import CSV link must appear when supports_csv_import=true: {html}"
        );
        assert!(
            !html.contains("export.csv"),
            "Download CSV link must not appear when supports_csv_export=false: {html}"
        );
    }

    #[test]
    fn list_page_hides_csv_buttons_when_both_disabled() {
        use crate::traits::ListResult;
        let r = dummy_registry();
        let fields = vec![AdminField::new("name", AdminFieldKind::Text)];
        let result = ListResult {
            records: vec![],
            total: 0,
            page: 1,
            per_page: 25,
        };
        let html = model_list_page(
            &test_chrome(&r),
            &ModelListView {
                model_slug: "widgets",
                model_name_plural: "Widgets",
                fields: &fields,
                actions: &[],
                result: &result,
                search_query: "",
                sort_by: None,
                sort_dir: SortDirection::Asc,
                filters: &[],
                supports_csv_export: false,
                supports_csv_import: false,
            },
        )
        .into_string();
        assert!(
            !html.contains("export.csv"),
            "no export link when disabled: {html}"
        );
        assert!(
            !html.contains("/import"),
            "no import link when disabled: {html}"
        );
    }

    #[test]
    fn admin_js_does_not_contain_inline_event_handlers() {
        // Sanity-check the shipped JS: has the behaviours we expect.
        let js = include_str!("admin.js");
        assert!(
            js.contains("select-all"),
            "admin.js should wire the select-all checkbox"
        );
        assert!(
            js.contains("removeAttribute(\"name\")"),
            "admin.js should strip blank password input names"
        );
    }

    #[test]
    fn admin_js_uses_confirm_dialog_as_primary_path() {
        // Issue #1233: the bulk-action confirm's primary path is the
        // server-rendered #admin-bulk-confirm <dialog>
        // (autumn_web::widgets::modal), not the native window.confirm().
        let js = include_str!("admin.js");
        assert!(js.contains("data-bulk-confirm"), "{js}");
        assert!(js.contains("showModal"), "{js}");
    }

    #[test]
    fn admin_js_window_confirm_only_reached_as_showmodal_fallback() {
        // Code-review fix: window.confirm() must not be the primary confirm
        // mechanism, but it IS kept as a fallback for browsers without
        // <dialog>.showModal support — otherwise a destructive bulk action
        // would submit with zero confirmation on those browsers (fail-open).
        // Verify it's only reachable after the showModal support guard, not
        // called unconditionally earlier in the file.
        let js = include_str!("admin.js");
        let guard_idx = js
            .find("!dialog.showModal")
            .unwrap_or_else(|| panic!("must feature-detect <dialog>.showModal support: {js}"));
        // Search for the actual call site (not just the substring
        // "window.confirm", which also appears in an explanatory comment
        // earlier in the file).
        let confirm_idx = js
            .find("window.confirm(message)")
            .unwrap_or_else(|| panic!("must keep a window.confirm() fallback: {js}"));
        assert!(
            confirm_idx > guard_idx,
            "window.confirm() must only be reached after the showModal support guard: {js}"
        );
    }

    #[test]
    fn admin_js_defers_showmodal_fallback_resubmit() {
        // Regression (caught by a real-browser Playwright check, not by any
        // string-matching test): calling form.requestSubmit() synchronously
        // from within that same form's still-dispatching `submit` event
        // handler is a no-op per the HTML spec's reentrancy guard ("if
        // form's firing submit event is true, then return"). The
        // window.confirm() fallback branch runs inside that handler, so its
        // resubmit must be deferred (e.g. via setTimeout) past the current
        // dispatch — otherwise the confirmed action silently never submits.
        let js = include_str!("admin.js");
        let confirm_idx = js
            .find("window.confirm(message)")
            .unwrap_or_else(|| panic!("must keep a window.confirm() fallback: {js}"));
        let defer_idx = js
            .find("setTimeout")
            .unwrap_or_else(|| panic!("fallback resubmit must be deferred: {js}"));
        assert!(
            defer_idx > confirm_idx,
            "the deferred resubmit must be inside the window.confirm() fallback branch: {js}"
        );
    }

    #[test]
    fn admin_js_requestsubmit_has_form_submit_fallback() {
        // PR review (gemini-code-assist): form.requestSubmit() shipped later
        // than <dialog> support in some browsers (e.g. Safari 15.4-15.6 has
        // <dialog> but not requestSubmit, which arrived in Safari 16) and
        // may be absent in older headless test runners — calling it
        // unguarded throws a TypeError. Both call sites must go through a
        // feature-detected fallback to form.submit() instead of calling
        // requestSubmit directly.
        let js = include_str!("admin.js");
        assert!(
            js.contains(r#"typeof form.requestSubmit === "function""#),
            "must feature-detect requestSubmit before calling it: {js}"
        );
        assert!(
            js.contains("form.submit();"),
            "must fall back to form.submit() when requestSubmit is unavailable: {js}"
        );
        // The only *call statement* invoking requestSubmit() should be
        // inside the feature-detected submitForm() helper itself (matched
        // with a trailing `;` so an explanatory comment mentioning the same
        // method name doesn't also count) — every other resubmit call site
        // routes through submitForm(form) instead.
        assert_eq!(
            js.matches("form.requestSubmit();").count(),
            1,
            "form.requestSubmit() should only be called from inside the \
             feature-detected submitForm() helper, not unguarded elsewhere: {js}"
        );
        assert_eq!(
            js.matches("submitForm(form);").count(),
            2,
            "both bulk-action resubmit call sites must route through submitForm(): {js}"
        );
    }

    #[test]
    fn admin_js_clears_bulk_confirmed_before_fallback_submit() {
        // PR review (chatgpt-codex-connector): form.submit() (the
        // requestSubmit-unavailable fallback) bypasses the 'submit' event
        // entirely, so the top-level submit handler's `bulkConfirmed`
        // cleanup never runs for that path. Without an explicit clear here,
        // a bfcache-restored page after that fallback submit would carry a
        // stale "confirmed" flag into the next, unrelated bulk-action
        // attempt and skip its confirmation dialog. The clear must happen
        // in the same branch as (and before) the form.submit() fallback
        // call, not just "somewhere in the file".
        let js = include_str!("admin.js");
        let fallback_idx = js
            .find("form.submit();")
            .unwrap_or_else(|| panic!("must keep a form.submit() fallback: {js}"));
        // `find` (first occurrence), not `rfind`: the top-level submit-event
        // handler has its own, unrelated "delete ...;" later in the file
        // (its normal one-shot-flag consumption on a genuine event) — this
        // must find the one inside submitForm() itself, which comes first.
        let clear_idx = js
            .find("delete form.dataset.bulkConfirmed;")
            .unwrap_or_else(|| {
                panic!("must clear bulkConfirmed before the form.submit() fallback: {js}")
            });
        assert!(
            clear_idx < fallback_idx,
            "bulkConfirmed must be cleared BEFORE the form.submit() fallback call \
             (form.submit() bypasses the submit event, so clearing it after — or \
             relying on the submit-event listener to clear it — never happens): {js}"
        );
        // Clearing must live inside submitForm() itself, not just at one of
        // its call sites, so it applies regardless of which call site
        // triggers the fallback path.
        let submit_form_idx = js
            .find("function submitForm(form)")
            .unwrap_or_else(|| panic!("submitForm() helper must exist: {js}"));
        assert!(
            submit_form_idx < clear_idx && clear_idx < fallback_idx,
            "the bulkConfirmed clear must be inside submitForm(), immediately \
             guarding its form.submit() fallback: {js}"
        );
    }

    #[test]
    fn pagination_range_start_underflow_protection() {
        // The start calculation could previously panic in debug mode if current was 0.
        let result = crate::traits::ListResult {
            total: 10,
            per_page: 5,
            page: 0,
            records: vec![],
        };
        // render_pagination itself expects the request page, which is usually clamped to >=1,
        // but just to verify it won't panic if it somehow gets 0:
        let _ = render_pagination(
            &result,
            "y",
            "x",
            None,
            crate::traits::SortDirection::Asc,
            "",
            "",
        );
    }

    // ── Runtime config page tests ────────────────────────────────────────────

    #[test]
    fn config_page_empty_shows_no_keys_registered_message() {
        let r = dummy_registry();
        let html = config_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            &[],
        )
        .into_string();
        assert!(
            html.contains("No config keys have been registered"),
            "empty state message missing: {html}"
        );
        assert!(
            html.contains("Runtime Config"),
            "page title missing: {html}"
        );
    }

    #[test]
    fn config_page_renders_key_name_type_and_value() {
        use autumn_web::runtime_config::{ConfigEntry, ConfigValue, ConfigValueType};

        let r = dummy_registry();
        let entries = vec![ConfigEntry {
            name: "max_upload_mb".to_owned(),
            value_type: ConfigValueType::Int,
            current: ConfigValue::Int(50),
            default: ConfigValue::Int(50),
            is_overridden: false,
            description: Some("Max upload in MB".to_owned()),
        }];
        let html = config_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            &entries,
        )
        .into_string();
        assert!(html.contains("max_upload_mb"), "key name missing: {html}");
        assert!(
            html.contains("Max upload in MB"),
            "description missing: {html}"
        );
        assert!(
            html.contains(r#"action="/admin/config/max_upload_mb/set""#),
            "set form action missing: {html}"
        );
        assert!(
            html.contains(r#"href="/admin/config/max_upload_mb/history""#),
            "history link missing: {html}"
        );
    }

    #[test]
    fn config_page_overridden_key_shows_unset_form() {
        use autumn_web::runtime_config::{ConfigEntry, ConfigValue, ConfigValueType};

        let r = dummy_registry();
        let entries = vec![ConfigEntry {
            name: "rate_limit".to_owned(),
            value_type: ConfigValueType::Int,
            current: ConfigValue::Int(200),
            default: ConfigValue::Int(100),
            is_overridden: true,
            description: None,
        }];
        let html = config_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            &entries,
        )
        .into_string();
        assert!(
            html.contains(r#"action="/admin/config/rate_limit/unset""#),
            "unset form should appear for overridden key: {html}"
        );
    }

    #[test]
    fn config_page_shows_overridden_status() {
        use autumn_web::runtime_config::{ConfigEntry, ConfigValue, ConfigValueType};

        let r = dummy_registry();
        let entries = vec![ConfigEntry {
            name: "rate_limit".to_owned(),
            value_type: ConfigValueType::Int,
            current: ConfigValue::Int(200),
            default: ConfigValue::Int(100),
            is_overridden: true,
            description: None,
        }];
        let html = config_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            &entries,
        )
        .into_string();
        assert!(
            html.to_lowercase().contains("overridden"),
            "overridden status missing: {html}"
        );
    }

    #[test]
    fn config_page_shows_default_status_for_unoverridden_key() {
        use autumn_web::runtime_config::{ConfigEntry, ConfigValue, ConfigValueType};

        let r = dummy_registry();
        let entries = vec![ConfigEntry {
            name: "feature_flag".to_owned(),
            value_type: ConfigValueType::Bool,
            current: ConfigValue::Bool(false),
            default: ConfigValue::Bool(false),
            is_overridden: false,
            description: None,
        }];
        let html = config_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            &entries,
        )
        .into_string();
        assert!(
            html.to_lowercase().contains("default"),
            "default status missing: {html}"
        );
    }

    #[test]
    fn config_page_embeds_csrf_token_in_forms() {
        use autumn_web::runtime_config::{ConfigEntry, ConfigValue, ConfigValueType};

        let r = dummy_registry();
        let entries = vec![ConfigEntry {
            name: "timeout_secs".to_owned(),
            value_type: ConfigValueType::Int,
            current: ConfigValue::Int(30),
            default: ConfigValue::Int(30),
            is_overridden: false,
            description: None,
        }];
        let html = config_page(
            &AdminChrome {
                csrf_token: "csrf-tok-789",
                csrf_form_field: "authenticity_token",
                ..test_chrome(&r)
            },
            &entries,
        )
        .into_string();
        assert!(
            html.contains(r#"name="authenticity_token" value="csrf-tok-789""#),
            "CSRF token not embedded in config forms: {html}"
        );
    }

    #[test]
    fn config_history_page_shows_empty_state() {
        let r = dummy_registry();
        let html = config_history_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            "rate_limit",
            &[],
        )
        .into_string();
        assert!(
            html.contains("No changes recorded"),
            "empty history message missing: {html}"
        );
        assert!(html.contains("rate_limit"), "key name missing: {html}");
    }

    #[test]
    fn config_history_page_renders_change_records() {
        use autumn_web::runtime_config::{ConfigChangeRecord, ConfigValue};

        let r = dummy_registry();
        let history = vec![ConfigChangeRecord {
            key: "rate_limit".to_owned(),
            old_value: Some(ConfigValue::Int(100)),
            new_value: Some(ConfigValue::Int(200)),
            actor: Some("ops@example.com".to_owned()),
            timestamp_secs: 1_700_000_000,
        }];
        let html = config_history_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            "rate_limit",
            &history,
        )
        .into_string();
        assert!(html.contains("rate_limit"), "key name missing: {html}");
        assert!(html.contains("ops@example.com"), "actor missing: {html}");
        assert!(html.contains("100"), "old value missing: {html}");
        assert!(html.contains("200"), "new value missing: {html}");
    }

    #[test]
    fn config_history_page_handles_unset_record() {
        use autumn_web::runtime_config::{ConfigChangeRecord, ConfigValue};

        let r = dummy_registry();
        let history = vec![ConfigChangeRecord {
            key: "flag".to_owned(),
            old_value: Some(ConfigValue::Bool(true)),
            new_value: None,
            actor: None,
            timestamp_secs: 0,
        }];
        let html = config_history_page(
            &AdminChrome {
                csrf_token: "tok",
                ..test_chrome(&r)
            },
            "flag",
            &history,
        )
        .into_string();
        assert!(html.contains("flag"), "key name missing: {html}");
        // The null actor should render as a dash placeholder.
        assert!(html.contains("—"), "null actor placeholder missing: {html}");
    }

    #[test]
    fn format_timestamp_formats_unix_epoch() {
        let s = format_timestamp(0);
        assert!(s.contains("1970"), "epoch should format as 1970: {s}");
    }

    #[test]
    fn format_timestamp_formats_known_instant() {
        // 2023-11-14 22:13:20 UTC
        let s = format_timestamp(1_700_000_000);
        assert!(s.contains("2023"), "expected 2023 in formatted output: {s}");
    }

    // ── Impersonation banner (#1394) ─────────────────────────────────────

    fn banner_state(target: &str, operator: &str) -> ImpersonationBanner {
        ImpersonationBanner {
            effective_user_id: target.to_owned(),
            impersonator_id: operator.to_owned(),
            admin_prefix: "/admin".to_owned(),
            csrf_token: String::new(),
            csrf_form_field: String::new(),
            return_to: String::new(),
        }
    }

    #[test]
    fn banner_names_both_parties_and_offers_a_revert() {
        let html = impersonation_banner(&banner_state("user-9", "admin-1")).into_string();
        assert!(html.contains("Viewing as"), "{html}");
        assert!(html.contains("user-9"), "{html}");
        assert!(html.contains("admin-1"), "{html}");
        assert!(html.contains("Stop impersonating"), "{html}");
        assert!(
            html.contains(r#"action="/admin/impersonate/stop""#),
            "{html}"
        );
        assert!(html.contains(r#"method="post""#), "{html}");
    }

    #[test]
    fn banner_omits_the_csrf_field_when_no_token_is_available() {
        // `CsrfLayer` is off outside the prod profile; rendering `name="" value=""`
        // would be a broken field rather than an absent one.
        let html = impersonation_banner(&banner_state("user-9", "admin-1")).into_string();
        assert!(!html.contains(r#"type="hidden""#), "{html}");
    }

    #[test]
    fn banner_renders_the_csrf_field_with_the_configured_name() {
        let mut banner = banner_state("user-9", "admin-1");
        banner.csrf_token = "tok-123".to_owned();
        banner.csrf_form_field = "authenticity_token".to_owned();
        let html = impersonation_banner(&banner).into_string();
        assert!(
            html.contains(r#"name="authenticity_token" value="tok-123""#),
            "{html}"
        );
    }

    #[test]
    fn banner_falls_back_to_the_default_csrf_field_name() {
        let mut banner = banner_state("user-9", "admin-1");
        banner.csrf_token = "tok-123".to_owned();
        let html = impersonation_banner(&banner).into_string();
        assert!(html.contains(r#"name="_csrf" value="tok-123""#), "{html}");
    }

    #[test]
    fn banner_action_survives_a_trailing_slash_on_the_prefix() {
        let mut banner = banner_state("user-9", "admin-1");
        banner.admin_prefix = "/back-office/".to_owned();
        let html = impersonation_banner(&banner).into_string();
        assert!(
            html.contains(r#"action="/back-office/impersonate/stop""#),
            "{html}"
        );
    }

    #[test]
    fn banner_carries_return_to_only_when_set() {
        let plain = impersonation_banner(&banner_state("user-9", "admin-1")).into_string();
        assert!(!plain.contains("return_to"), "{plain}");

        let with_return =
            impersonation_banner(&banner_state("user-9", "admin-1").returning_to("/dashboard"))
                .into_string();
        assert!(
            with_return.contains(r#"name="return_to" value="/dashboard""#),
            "{with_return}"
        );
    }

    #[test]
    fn banner_escapes_the_user_ids_it_renders() {
        let html = impersonation_banner(&banner_state("<script>alert(1)</script>", "admin-1"))
            .into_string();
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
    }

    #[test]
    fn the_admin_layout_ships_the_banner_styles() {
        assert!(
            IMPERSONATION_BANNER_CSS.contains(".autumn-impersonation-banner"),
            "{IMPERSONATION_BANNER_CSS}"
        );
    }

    // ── admin_layout nav (#1134) ─────────────────────────────────────────

    fn render_layout(active_slug: Option<&str>) -> String {
        let registry = AdminRegistry::new();
        admin_layout(
            &AdminChrome {
                csrf_token: "tok",
                show_config: true,
                ..test_chrome(&registry)
            },
            active_slug,
            "Title",
            &html! {},
        )
        .into_string()
    }

    #[test]
    fn admin_layout_dashboard_active_has_aria_current() {
        let html = render_layout(None);
        assert_eq!(html.matches(r#"aria-current="page""#).count(), 1, "{html}");
        assert!(
            html.contains(r#"href="/admin" class="autumn-active" aria-current="page""#),
            "{html}"
        );
    }

    #[test]
    fn admin_layout_jobs_active_has_aria_current() {
        let html = render_layout(Some(JOBS_NAV_SLUG));
        assert_eq!(html.matches(r#"aria-current="page""#).count(), 1, "{html}");
        assert!(
            html.contains(r#"href="/admin/jobs" class="autumn-active" aria-current="page""#),
            "{html}"
        );
    }

    #[test]
    fn admin_layout_runtime_config_active_has_aria_current() {
        let html = render_layout(Some(RUNTIME_CONFIG_NAV_SLUG));
        assert_eq!(html.matches(r#"aria-current="page""#).count(), 1, "{html}");
        assert!(
            html.contains(r#"href="/admin/config" class="autumn-active" aria-current="page""#),
            "{html}"
        );
    }

    #[test]
    fn admin_layout_no_active_slug_has_no_dashboard_aria_current() {
        // active_slug = Some(...) for an unrelated slug: Dashboard must not
        // claim the active state, and nothing else should either since the
        // registry is empty (no model nav items).
        let html = render_layout(Some(JOBS_NAV_SLUG));
        assert!(
            !html.contains(r#"href="/admin" class="autumn-active""#),
            "dashboard must not be active: {html}"
        );
    }

    // ── admin_layout nav_bar (#1137) ──────────────────────────────────────

    use crate::registry::tests::DummyModel;

    fn render_layout_with_registry(registry: &AdminRegistry, active_slug: Option<&str>) -> String {
        admin_layout(
            &AdminChrome {
                csrf_token: "tok",
                show_config: true,
                ..test_chrome(registry)
            },
            active_slug,
            "Title",
            &html! {},
        )
        .into_string()
    }

    #[test]
    fn admin_layout_renders_nav_bar_sidebar() {
        let html = render_layout(None);
        assert!(html.contains("autumn-nav--sidebar"), "{html}");
        assert!(
            html.contains(r#"class="autumn-nav autumn-nav--sidebar admin-sidebar""#),
            "{html}"
        );
        assert!(html.contains(r#"aria-label="Admin navigation""#), "{html}");
    }

    #[test]
    fn admin_layout_brand_uses_nav_brand_class() {
        let html = render_layout(None);
        assert!(html.contains("autumn-nav__brand"), "{html}");
        assert!(html.contains("🍂 Autumn Admin"), "{html}");
        assert!(!html.contains(r#"class="admin-logo""#), "{html}");
    }

    #[test]
    fn admin_layout_sections_render_as_nav_sections_without_models() {
        let html = render_layout(None);
        assert!(
            html.contains(r#"<li class="autumn-nav__section">System</li>"#),
            "{html}"
        );
        assert!(!html.contains("Models"), "{html}");
    }

    #[test]
    fn admin_layout_sections_render_as_nav_sections_with_models() {
        let mut registry = AdminRegistry::new();
        registry.register(DummyModel {
            slug: "projects",
            name: "Projects",
        });
        let html = render_layout_with_registry(&registry, None);
        assert!(
            html.contains(r#"<li class="autumn-nav__section">Models</li>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<li class="autumn-nav__section">System</li>"#),
            "{html}"
        );
        assert!(html.contains(r#"href="/admin/projects""#), "{html}");
    }

    #[test]
    fn admin_layout_actuator_link_is_plain() {
        let html = render_layout(None);
        assert!(html.contains(r#"href="/actuator/ui""#), "{html}");
        // Only one aria-current in the whole page: Dashboard's. The Actuator
        // link must never claim active state even though it's the last item.
        assert_eq!(html.matches(r#"aria-current="page""#).count(), 1, "{html}");
    }

    #[test]
    fn admin_layout_has_no_hand_rolled_nav_markup() {
        let html = render_layout(None);
        assert!(!html.contains(r#"class="admin-nav""#), "{html}");
        assert!(!html.contains("admin-logo"), "{html}");
    }

    #[test]
    fn admin_layout_loads_nav_bar_widget_runtime() {
        // nav_bar's hamburger toggle and any future dropdown depend on
        // autumn-widgets.js to reveal/wire them up; without it the toggle
        // stays permanently hidden and dead.
        let html = render_layout(None);
        let widgets_src = format!(
            r#"src="{}""#,
            autumn_web::assets::asset_url("js/autumn-widgets.js")
        );
        assert!(html.contains(&widgets_src), "{html}");
    }

    #[test]
    fn admin_sidebar_toggle_stays_hidden() {
        // The admin sidebar hides itself entirely below 768px (see the
        // .admin-sidebar { display: none } media rule) rather than using
        // nav_bar's own collapse-behind-a-hamburger UX, so the toggle must
        // never become visible even once autumn-widgets.js unhides it.
        assert!(ADMIN_CSS.contains(".autumn-nav__toggle"), "{ADMIN_CSS}");
    }

    // ── Flash rendering via shared helper (#1240) ─────────────────────────

    #[test]
    fn admin_layout_renders_flash_via_shared_helper() {
        use autumn_web::flash::FlashLevel;

        let registry = AdminRegistry::new();
        let messages = [
            FlashMessage {
                level: FlashLevel::Success,
                message: "Saved!".into(),
            },
            FlashMessage {
                level: FlashLevel::Error,
                message: "Boom".into(),
            },
        ];
        let html = admin_layout(
            &AdminChrome {
                csrf_token: "tok",
                messages: &messages,
                show_config: true,
                ..test_chrome(&registry)
            },
            None,
            "Title",
            &html! {},
        )
        .into_string();

        // Shared flash_messages() markup: grouped container + semantic
        // per-level classes.
        assert!(html.contains("autumn-flash-group"), "{html}");
        assert!(html.contains("autumn-flash--success"), "{html}");
        assert!(html.contains("autumn-flash--error"), "{html}");
        assert!(html.contains("Saved!") && html.contains("Boom"), "{html}");

        // Severity-driven live-region semantics come from the shared helper:
        // Success → polite status, Error → assertive alert.
        assert!(html.contains(r#"role="status""#), "{html}");
        assert!(html.contains(r#"aria-live="polite""#), "{html}");
        assert!(html.contains(r#"role="alert""#), "{html}");
        assert!(html.contains(r#"aria-live="assertive""#), "{html}");

        // The old hand-rolled `flash flash-<level>` banner markup is gone.
        assert!(!html.contains("flash flash-"), "{html}");

        // The shared flash stylesheet is inlined so the migrated banners are
        // actually styled (this selector only exists in the shared FLASH_CSS).
        assert!(html.contains(".autumn-flash-group{"), "{html}");
    }
}
