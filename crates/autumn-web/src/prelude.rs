//! Convenience re-exports for Autumn applications.
//!
//! Import everything commonly needed with a single glob:
//!
//! ```rust,ignore
//! use autumn_web::prelude::*;
//! ```
//!
//! This brings the following into scope:
//!
//! | Category | Items |
//! |----------|-------|
//! | Route macros | [`get`], [`post`], [`put`], [`delete`], [`routes`], [`main`] |
//! | HTML rendering | [`Html`], [`html!`](maud::html) |
//! | Extractors | [`Db`], [`Json`], [`Form`], [`Path`], [`Query`] |
//! | Error handling | [`AutumnError`], [`AutumnResult`] |
//! | State | [`AppState`] |
//!
//! For less common types (configuration, middleware, upstream crate access),
//! use targeted imports from [`autumn_web::config`](crate::config),
//! [`autumn_web::middleware`](crate::middleware), or
//! [`autumn_web::reexports`](crate::reexports).

// ── Route macros ─────────────────────────────────────────────────
/// HTTP redirect response.
pub use crate::Redirect;
/// Typed path helper extension trait (`.with_query()`).
pub use crate::paths::PathExt;
/// WebSocket route macro.
#[cfg(feature = "ws")]
pub use autumn_macros::ws;
/// HTTP method route macros, main macro, and route collection.
pub use autumn_macros::{
    api_doc, authorize, cached, cached_impl, delete, event, event_consumer, feature_flag, get, job,
    jobs, listener, listeners, main, oauth2_callback, one_off_tasks, patch, paths, post, public,
    put, query_budget, routes, scheduled, secured, static_get, static_routes, step_up, task, tasks,
    throttle,
};
/// Define a service for cross-model orchestration and non-DB side effects.
#[cfg(feature = "db")]
pub use autumn_macros_model::service;

/// Service-to-service wire contracts (#1755): mark an endpoint, derive a DTO's
/// wire shape, and check a caller's call sites against the callee.
pub use crate::wire::NoBody;
/// Generate a typed client for another Autumn service (#1755).
#[cfg(feature = "http-client")]
pub use autumn_macros::wire_client;
pub use autumn_macros::{WireShape, contract_checked, endpoint};

/// Declare a named agent authority envelope (#1691).
pub use crate::authority_grant;
/// Declare a handler agent-operable and check its effects against a grant (#1691).
pub use autumn_macros::agent_operable;
#[cfg(feature = "mail")]
pub use autumn_macros::{mail_previews, mailer, mailer_preview};

// ── Rendering ────────────────────────────────────────────────────
/// Typed accessible UI primitives — accessible name enforced at compile time.
/// See [`crate::a11y`] for the full API.
#[cfg(feature = "maud")]
pub use crate::a11y::{Button, ButtonType, Img, Link, MenuItem, TextField};
/// Resolve a logical static asset path to a fingerprinted URL in release builds.
pub use crate::assets::asset_url;
/// Render a `<script>` tag with SRI integrity for a named vendored JS dependency.
#[cfg(feature = "maud")]
pub use crate::assets::javascript_include_tag;
/// Cache a rendered Maud fragment keyed by `(identity, version)`; the `_in`
/// variants add a cache-key namespace so a repository write can invalidate the
/// fragment as a group (#1716).
#[cfg(feature = "maud")]
pub use crate::cache::{
    cache_fragment, cache_fragment_global, cache_fragment_global_in, cache_fragment_in,
};
/// The old name of [`Html`]. It is deprecated: use [`Html`].
#[cfg(feature = "maud")]
#[allow(deprecated)]
pub use maud::Markup;
/// Maud HTML templating types.
#[cfg(feature = "maud")]
pub use maud::{Html, html};

// ── Extractors ───────────────────────────────────────────────────
/// Canary traffic-routing extractor (reads the `X-Canary` header).
pub use crate::canary::CanaryRoute;
/// Database connection extractor.
#[cfg(feature = "db")]
pub use crate::db::Db;
/// Lazy database connection extractor. Use instead of `Db` alongside a body
/// extractor. See [`crate::db::LazyDb`].
#[cfg(feature = "db")]
pub use crate::db::LazyDb;
/// Transaction isolation levels and retry options for [`crate::db::Db::tx_with`].
#[cfg(feature = "db")]
pub use crate::db::{IsolationLevel, TxOptions};
/// Typed domain event bus publisher extractor. The `Event` trait it works with
/// lives at [`crate::events::Event`] (kept out of the prelude to avoid clashing
/// with [`crate::sse::Event`]).
pub use crate::events::Events;
/// Current request path extractor, for path-aware view helpers like `nav_link`.
pub use crate::extract::CurrentPath;
/// Form data extractor.
pub use crate::extract::Form;
/// JSON request/response type.
pub use crate::extract::Json;
/// Multipart extractor with upload policy helpers.
#[cfg(feature = "multipart")]
pub use crate::extract::Multipart;
/// Path extractor.
pub use crate::extract::Path;
/// Query extractor.
pub use crate::extract::Query;
/// Flash message extractor.
#[cfg(feature = "flash")]
pub use crate::flash::{Flash, FlashLevel, FlashMessage};
/// Accessible flash-banner renderer.
#[cfg(all(feature = "flash", feature = "maud"))]
pub use crate::flash::{FlashMessagesConfig, flash_messages, flash_messages_with};
/// Extension trait for adding htmx response headers.
#[cfg(feature = "htmx")]
pub use crate::htmx::HxResponseExt;
/// htmx request extractor and asset paths.
#[cfg(feature = "htmx")]
pub use crate::htmx::{
    HTMX_CSRF_JS_PATH, HTMX_JS_PATH, HTMX_SSE_JS_PATH, HxRequest, IDIOMORPH_JS_PATH,
};
/// Out-of-band multi-region swaps response builder.
#[cfg(all(feature = "htmx", feature = "maud"))]
pub use crate::htmx::{HtmxFragments, OobSwap};
/// Trait for live-broadcasting model fragments via `#[repository(Model, broadcasts = "topic")]`.
#[cfg(all(feature = "htmx", feature = "maud"))]
pub use crate::live::LiveFragment;
/// Named, cluster-wide distributed lock for run-once-across-replicas work.
#[cfg(feature = "db")]
pub use crate::lock::{FencingToken, Lock, LockError, LockGuard};
/// Fencing lease lock: a lease with a token that a resource can check.
#[cfg(all(feature = "db", not(feature = "sqlite")))]
pub use crate::lock::{LeaseGuard, LeaseLock};
/// Transactional email types and extractor.
#[cfg(feature = "mail")]
pub use crate::mail::{
    Mail, MailAttachment, MailConfig, MailDeliveryQueue, MailDeliveryQueueHandle, MailError,
    MailPreview, MailPreviewError, MailPreviewRegistry, MailTransport, Mailer, SmtpConfig, TlsMode,
    Transport,
};
/// Content-negotiated success responder: [`Negotiate`] extractor, its
/// [`Negotiated`] response, and the [`Format`] it resolves to — serve HTML to
/// browsers and JSON to API clients from one handler.
#[cfg(feature = "maud")]
pub use crate::negotiate::{Format, Negotiate, Negotiated};
#[cfg(all(feature = "presence", feature = "maud"))]
pub use crate::presence_badge;
#[cfg(all(
    feature = "presence",
    feature = "ws",
    feature = "maud",
    feature = "htmx"
))]
pub use crate::presence_stream;
/// Shard routing extractors and types for `[[database.shards]]` apps.
#[cfg(feature = "db")]
pub use crate::sharding::{ShardKey, ShardKeyOverride, ShardedDb, ShardedReadDb, Shards};
/// Server-Sent Events (SSE) support.
pub use crate::sse::{Event, Sse};
/// Structured CLI argument extractor for one-off `#[task]` handlers.
pub use crate::task::TaskArgs;
/// Real-time broadcast facade and channel registry.
#[cfg(feature = "ws")]
pub use crate::{
    Broadcast, BroadcastError, ChannelMessage, ChannelStats, Channels, ChannelsBackend,
    LocalChannelsBackend,
};
/// Distributed presence tracking extractor and related types.
#[cfg(feature = "presence")]
pub use crate::{Presence, PresenceEntry, PresenceEvent, PresenceHandle};
/// State extractor.
pub use axum::extract::State;
/// Trait for types that can be converted into an HTTP response.
pub use axum::response::IntoResponse;
/// HTTP methods — pass to [`crate::links::button_to`]/[`crate::links::button_to_with`].
pub use http::Method;
/// HTTP status codes.
pub use http::StatusCode;

// ── Conditional GET / ETag ───────────────────────────────────────
/// Declarative `Cache-Control` freshness builder — attach via a tuple or `.wrap(..)`.
pub use crate::etag::CacheControl;
/// `ETag` type for conditional-GET responses.
pub use crate::etag::ETag;
/// Tower middleware that auto-derives weak `ETag`s from response bodies.
pub use crate::etag::EtagLayer;
/// The outcome of a `fresh_when` call — call `.or(response)` to resolve.
pub use crate::etag::FreshWhen;
/// Conversion trait — implemented for `String`, `&str`, `i64`, `(NaiveDateTime, i64)`, `ETag`.
pub use crate::etag::IntoETag;
/// Start a `Cache-Control` freshness directive (`max-age`); defaults to `private`.
pub use crate::etag::cache_for;
/// One-liner conditional-GET helper; returns a [`FreshWhen`] resolved with `.or(response)`.
pub use crate::etag::fresh_when;
/// Derive a weak `ETag` from any [`Hash`] value.
pub use crate::etag::hash_etag;

// ── Error handling ───────────────────────────────────────────────
/// Structured audit event types.
pub use crate::audit::{AuditEvent, AuditStatus};
/// Framework error and result types.
pub use crate::error::{AutumnError, AutumnResult};

// ── Tenancy ─────────────────────────────────────────────────────
/// Per-tenant in-process memory accounting cells and registry.
pub use crate::tenant_cell::{TenantCell, TenantCellHandle, TenantCellRegistry};

// ── Pagination ──────────────────────────────────────────────────
/// Pagination primitives — offset and cursor extractors and wrappers.
pub use crate::pagination::{CursorPage, CursorRequest, ListQuery, Page, PageRequest, SortDir};
/// Reusable Maud pager renderers and options — render an accessible,
/// filter-preserving, htmx-ready pager from a [`Page`]/[`CursorPage`] in one
/// line. See [`crate::ui::pagination`] for the full API.
#[cfg(feature = "maud")]
pub use crate::ui::pagination::{PagerOptions, cursor_pagination_nav, pagination_nav};

// ── Validation ──────────────────────────────────────────────────
/// Auto-validating extractor and proof-of-validation newtype.
pub use crate::validation::{Valid, ValidateExt, Validated};
/// Declare who may submit an input type: `#[derive(Input)]` and `#[input(submit = …)]`.
pub use autumn_macros::Input;
/// Validation trait — derive with `#[derive(Validate)]` on form/model types.
pub use validator::Validate;

// ── Form ─────────────────────────────────────────────────────────
/// Changeset-style form helpers: [`Changeset`], [`ChangesetForm`], [`IntoChangeset`].
///
/// See [`crate::form`] for the full surface including Maud rendering helpers.
pub use crate::form::{Changeset, ChangesetForm, IntoChangeset};

// ── Display & search widgets ───────────────────────────────────────
/// Rewrite a path to point at a different locale's prefixed URL (issue
/// #1251). Plain string logic — no `maud` dependency — so it's available
/// regardless of the `maud` feature, unlike [`locale_switcher`] above which
/// renders `maud::Html`.
pub use crate::widgets::localized_path;
/// Widget configuration types and rendering helpers. The search and social
/// families need their features (#3408).
///
/// See [`crate::widgets`] for the full API.
#[cfg(feature = "maud")]
pub use crate::widgets::{
    AccordionConfig, AlertConfig, AlertVariant, AvatarConfig, AvatarGroupConfig, AvatarSize,
    BadgeConfig, BadgeVariant, ButtonConfig, ButtonGroupConfig, ButtonSize, ButtonVariant,
    CardConfig, CollapsibleConfig, Column, ConfirmActionConfig, Crumb, Cta, CtaStyle,
    DEFAULT_AVATAR_GROUP_MAX, DEFAULT_TOAST_DURATION, DEFAULT_TOAST_REGION_ID, DataTableConfig,
    DialogSize, DrawerConfig, DrawerSide, EmptyStateConfig, HeadingLevel, HeroConfig,
    MAX_SKELETON_COUNT, MenuEntry, MeterConfig, ModalConfig, NavBarConfig, NavBarLayout, NavItem,
    NavLinkMatch, NavMenu, PopoverAlign, PopoverConfig, PopoverSide, ProgressConfig,
    SeparatorConfig, SkeletonConfig, SkeletonShape, SpinnerConfig, SpinnerSize, ToastConfig,
    TooltipConfig, TooltipPlacement, accordion, alert, alert_with, avatar, avatar_group,
    avatar_group_with, badge, badge_with, breadcrumb, button, button_group, button_group_with,
    card, collapsible, collapsible_with, confirm_action, data_table, drawer, drawer_trigger,
    dropdown_menu, empty_state, empty_state_with, error_summary, hero, kbd, kbd_combo,
    locale_switcher, meter, meter_with, modal, modal_close_button, modal_trigger, nav_bar,
    nav_link, nav_link_matched, popover, progress, progress_with, property_list, separator,
    separator_with, skeleton, skeleton_with, spinner, spinner_with, stat_card, status_tag, tabs,
    toast, toast_in, toast_region, toast_with, tooltip, tooltip_with,
};
#[cfg(feature = "widgets-search")]
pub use crate::widgets::{
    ActiveSearchConfig, AutocompleteConfig, SearchMethod, active_search, active_search_empty_state,
    active_search_input, active_search_results, autocomplete_create_option,
    autocomplete_empty_state, autocomplete_input, autocomplete_input_for, autocomplete_option,
};
#[cfg(feature = "widgets-social")]
pub use crate::widgets::{
    CommentThread, CommentView, FeedConfig, FeedMode, ReactionControls, comment_thread, feed_page,
    infinite_feed, reaction_controls,
};
/// The `#[commentable]` constructors of the social widgets:
/// `CommentView::from_thread` and `CommentThread::from_spec`.
#[cfg(all(feature = "db", feature = "widgets-social"))]
pub use crate::widgets::{CommentThreadFromSpec, CommentViewFromThread};

// ── Widget stories ───────────────────────────────────────────────
/// Widget story macro for the `/_stories` gallery: `story!{ "Group", "Name", { ... } }`.
#[cfg(feature = "maud")]
pub use crate::stories::story;
/// Widget story gallery types (registered via `AppBuilder::with_story_gallery`)
/// and the error returned by `Story::render`.
///
/// See [`crate::stories`] for the full API.
#[cfg(feature = "maud")]
pub use crate::stories::{Story, StoryGallery, StoryRegistry, StoryRenderError};

// ── Link helpers ─────────────────────────────────────────────────
/// Safe, method-aware `<a>`/`<form>` link helpers: [`crate::links::link_to`]
/// for GET navigation and [`crate::links::button_to`] for CSRF-protected,
/// method-override action buttons.
///
/// See [`crate::links`] for the full API.
#[cfg(feature = "maud")]
pub use crate::links::{
    ButtonToOptions, LinkToOptions, button_to, button_to_with, link_to, link_to_with,
};

// ── Hooks ───────────────────────────────────────────────────────
/// Mutation hook types for repository lifecycle callbacks.
#[cfg(feature = "db")]
pub use crate::hooks::{
    DraftField, FieldDiff, MutationContext, MutationHooks, MutationOp, Patch, UpdateDraft,
};
/// Adds the serde attributes that each `Patch<T>` field of a hand-written struct needs.
#[cfg(feature = "db")]
pub use autumn_macros::patch_input;

// ── Session & Auth ──────────────────────────────────────────────
/// Extractor for the verified principal ID on bearer-token-protected routes.
pub use crate::auth::ApiToken;
/// Auth extractor for retrieving the authenticated user (session-based).
pub use crate::auth::Auth;
/// Tower layer that validates `Authorization: Bearer <token>` on API routes.
pub use crate::auth::RequireApiToken;
/// Request-scoped log context helper: attach a custom field to the current
/// request so it is carried in the context for structured log consumers (the
/// actuator log buffer, the access line, any context-aware layer). See
/// [`crate::log::context`] for the full surface.
pub use crate::log::context::with_log_field;
/// In-app notifications service/extractor (persistent per-recipient feed
/// with read/unread state). See [`crate::notifications`] for the full surface.
pub use crate::notifications::Notifications;
/// Web Push service/extractor (deliver a notification to a subscribed browser
/// even when the app's tab is closed). See [`crate::push`] for the full
/// surface.
#[cfg(feature = "push")]
pub use crate::push::{PushMessage, WebPush};
/// Session extractor for accessing per-user session data.
pub use crate::session::Session;
/// Tenant extractor and context helpers.
pub use crate::tenancy::{Tenant, with_tenant};

// ── Authorization ────────────────────────────────────────────────
/// Record-level authorization primitives. See
/// [`crate::authorization`] for the full surface.
pub use crate::authorization::{Policy, PolicyContext, Scope, ScopeQuery, Scoped};

// ── Security ───────────────────────────────────────────────────
/// Per-request CSP nonce extractor for embedding in inline `<script>` and `<style>` tags.
pub use crate::security::CspNonce;
/// Configured CSRF form field name; use alongside [`CsrfToken`] to honour
/// custom `security.csrf.form_field` values in hand-written templates.
pub use crate::security::CsrfFormField;
/// CSRF token extractor for embedding in forms.
pub use crate::security::CsrfToken;
/// CSRF token header name extractor.
pub use crate::security::CsrfTokenHeader;
/// CAPTCHA widget helper — emits provider-specific markup (Turnstile or hCaptcha).
/// Requires `bot_protection.enabled = true` in `autumn.toml`.
#[cfg(feature = "maud")]
pub use crate::security::bot_protection_widget;
/// Signed webhook extractor and configuration helpers.
pub use crate::webhook::{
    SignedWebhook, WebhookEndpointConfig, WebhookProvider, WebhookReplayBackend,
    WebhookReplayConfig,
};

// ── Outbound HTTP client ─────────────────────────────────────────
/// Traced outbound HTTP client with automatic retries and test-mock support.
///
/// Declare it as a handler parameter to get a client pre-configured from
/// `[http.client]` config and wired into the test mock harness.
#[cfg(feature = "http-client")]
pub use crate::http_client::Client;

// ── Circuit Breaker ──────────────────────────────────────────────
pub use crate::circuit_breaker::{
    CancelledCallOutcome, CircuitBreaker, CircuitBreakerError, CircuitBreakerPolicy, CircuitState,
};

// ── SEO helpers ──────────────────────────────────────────────────
/// Per-page SEO meta tag builder (title, description, canonical, OG, Twitter).
pub use crate::seo::SeoMeta;
/// Sitemap change frequency values.
pub use crate::seo::SitemapChangefreq;
/// A single sitemap entry (URL, lastmod, changefreq, priority).
pub use crate::seo::SitemapEntry;
/// Trait for dynamic sitemap URL providers (e.g. database-driven blog posts).
pub use crate::seo::SitemapSource;

// ── Application state ────────────────────────────────────────────
/// Shared application state (for custom extractors).
pub use crate::state::AppState;

// ── Time ─────────────────────────────────────────────────────────
/// Deterministic, injectable wall-clock extractor.
///
/// Use in handlers instead of `Timestamp::now()` to make time-sensitive
/// logic testable without sleeping. Override via `TestApp::with_clock`.
pub use crate::time::{Clock, MonotonicInstant};

// ── Feature flags ─────────────────────────────────────────────────
/// The main feature-flag service, typically stored as an `AppState` extension.
#[cfg(feature = "feature-flags")]
pub use crate::feature_flags::FeatureFlagService;
/// Request-scoped feature flag extractor — call `flags.enabled("my_flag")`
/// in handlers to gate behaviour without a redeploy.
#[cfg(feature = "feature-flags")]
pub use crate::feature_flags::Flags;
/// In-memory flag store — use in tests and `dev` profile; swap for
/// `autumn_web::feature_flags::pg::PgFlagStore` in production.
#[cfg(feature = "feature-flags")]
pub use crate::feature_flags::InMemoryFlagStore;

// ── Internationalization ───────────────────────────────────────
/// Request-scoped locale extractor (resolves from query, cookie,
/// `Accept-Language`, and default in that order).
#[cfg(feature = "i18n")]
pub use crate::i18n::Locale;
/// Translation lookup macro with compile-time key validation — see
/// [`crate::i18n`] for usage.
#[cfg(feature = "i18n")]
pub use crate::i18n::t;

// ── Formatting ───────────────────────────────────────────────────
/// Currency, delimited-number, precision/separator configuration for
/// [`number_to_currency`]. See [`crate::format`] for the full API.
#[cfg(feature = "maud")]
pub use crate::format::CurrencyOptions;
/// Format a UTC timestamp with a strftime-style absolute format string.
#[cfg(feature = "maud")]
pub use crate::format::format_datetime;
/// Format a [`rust_decimal::Decimal`] as currency (`$1,234.50`) using sane defaults.
#[cfg(feature = "maud")]
pub use crate::format::number_to_currency;
/// Render a byte count as a human-readable size (`1.5 KB`).
#[cfg(feature = "maud")]
pub use crate::format::number_to_human_size;
/// Render an integer or decimal with grouped thousands (`1,234,567`).
#[cfg(feature = "maud")]
pub use crate::format::number_with_delimiter;
/// Render `"{count} {word}"`, pluralizing with a simple irregular-aware rule.
#[cfg(feature = "maud")]
pub use crate::format::pluralize;
/// Render `"{count} {word}"`, choosing between an explicit singular and plural.
#[cfg(feature = "maud")]
pub use crate::format::pluralize_with;
/// Render `"3 minutes ago"` / `"in 2 days"` relative to `now` (pass `clock.now()`
/// from the [`Clock`] extractor, or a [`crate::time::ClockSource`]
/// like [`crate::time::FixedClock`] in tests).
#[cfg(feature = "maud")]
pub use crate::format::time_ago_in_words;
/// Shorten text to at most `len` characters without splitting a UTF-8 character mid-byte.
#[cfg(feature = "maud")]
pub use crate::format::{truncate, truncate_with};
/// Shorten text to at most `n` whitespace-delimited words.
#[cfg(feature = "maud")]
pub use crate::format::{truncate_words, truncate_words_with};
/// Exact-precision decimal type accepted by [`number_to_currency`] and
/// [`number_with_delimiter`].
pub use rust_decimal::Decimal;

// ── Time zones ────────────────────────────────────────────────────
/// Request-scoped time zone extractor (resolves from user extension,
/// session, cookie, and query parameter — see [`crate::time_zone`]).
pub use crate::time_zone::TimeZone;
/// Newtype for auth middleware to publish the authenticated user's zone
/// into request extensions.
pub use crate::time_zone::UserTimeZone;
/// Render only the date portion in the given zone.
#[cfg(feature = "maud")]
pub use crate::time_zone::local_date;
/// Render a UTC timestamp as a `<time>` element in the given zone.
#[cfg(feature = "maud")]
pub use crate::time_zone::local_datetime;
/// Parse a browser `datetime-local` value as a local time in `tz` → UTC.
pub use crate::time_zone::parse_local_datetime;
/// Render a relative time string (e.g. "3 minutes ago") as a `<time>` element.
#[cfg(feature = "maud")]
pub use crate::time_zone::time_ago;
/// Format a UTC timestamp as a `datetime-local` input value in `tz`.
pub use crate::time_zone::to_local_input_value;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prelude_types_are_accessible() {
        let _state = AppState::test_default();
        let _err: AutumnResult<()> = Ok(());
    }

    #[test]
    fn json_type_works_through_prelude() {
        let json: Json<&str> = Json("ok");
        assert_eq!(json.0, "ok");
    }

    #[test]
    fn error_types_work_through_prelude() {
        let err = AutumnError::bad_request_msg("test");
        let result: AutumnResult<()> = Err(err);
        assert!(result.is_err());
    }

    #[cfg(feature = "maud")]
    #[test]
    fn maud_types_work_through_prelude() {
        let markup: Html = html! { "hello" };
        assert!(markup.into_string().contains("hello"));
    }

    #[cfg(feature = "maud")]
    #[test]
    fn format_helpers_work_through_prelude() {
        let price: Decimal = "9.5".parse().unwrap();
        assert_eq!(number_to_currency(price).into_string(), "$9.50");
        assert_eq!(pluralize(1, "comment").into_string(), "1 comment");
    }
}
