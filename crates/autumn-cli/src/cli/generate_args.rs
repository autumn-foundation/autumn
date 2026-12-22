//! Arguments of `generate`.

use clap::Subcommand;

/// Subcommands for `autumn generate`.
#[derive(Subcommand)]
pub enum GenerateCommands {
    /// Generate a `#[model]` struct, Diesel migration, and schema entry.
    ///
    /// Field types: String, Text, i32, i64, bool, f32, f64, Uuid, Timestamp
    /// (alias `DateTime`), `CivilDateTime` (alias `NaiveDateTime`), Date,
    /// `Vec<u8>`/Bytea, Attachment, references, `enum{a,b,...}`, `Option<...>`.
    ///
    /// `field:references` scaffolds a foreign key: a `field_id BIGINT` column
    /// with a `REFERENCES <table>(id)` constraint and an index, where `<table>`
    /// is the pluralised form of `field`. Append `?` for a nullable FK
    /// (`post:references?` -> `post_id: Option<i64>`).
    ///
    /// `field:enum{a,b,c}` scaffolds a closed-set column: a generated Rust
    /// enum (`PascalCase` variants) stored as `TEXT` with a `CHECK` constraint
    /// enumerating the allowed values, plus `--default field=variant` support.
    /// Quote the token in bash/zsh — an unquoted `enum{a,b}` is brace-expanded
    /// by the shell before `autumn` ever sees it.
    ///
    /// `field:Type:unique` (e.g. `email:String:unique`) scaffolds a `CREATE
    /// UNIQUE INDEX` for the column, distinct from the plain, non-unique
    /// `--index`/`--unique` output. `--unique FIELD` is the flag-based
    /// equivalent, mirroring `--index`'s ergonomics.
    ///
    /// `field:String:states(from -> to, from -> to: guard, ...)` declares a
    /// state machine on a non-nullable `String`/`Text` field: it emits a
    /// `#[state_machine(transitions(...))]` attribute so the model gains
    /// `transition_field_to`/`can_transition_field_to` guard-checked methods.
    /// Each `from -> to` edge may carry an optional `: guard` plain method
    /// name. Quote the token in bash/zsh so the shell doesn't split it.
    ///
    /// `field:String{encrypted}` stores the column encrypted at rest: it emits
    /// `#[encrypted]` on the model field, so the value is a base64 AES-256-GCM
    /// envelope on disk and a plain `String` in Rust. Use
    /// `{encrypted:deterministic}` when the column still needs
    /// `find_by`/`exists_by` lookups or a UNIQUE index — randomized ciphertext
    /// can never match an equality predicate, so those combinations are
    /// refused at generate time. `String`/`Text` and non-null only. Requires
    /// key material under `[active_record_encryption]`: run
    /// `autumn credentials edit`. Quote the token in bash/zsh (brace expansion).
    ///
    /// Examples:
    ///
    ///   autumn generate model Post title:String body:Text published:bool
    ///   autumn generate model Comment body:Text post:references
    ///   autumn generate model Post 'status:enum{draft,published,archived}'
    ///   autumn generate model User email:String:unique
    ///   autumn generate model Account 'token:String{encrypted}'
    ///   autumn generate model Page 'status:String:states(draft -> published, published -> archived)'
    #[command(verbatim_doc_comment)]
    Model {
        /// Resource name (`PascalCase` or `snake_case`, e.g. `Post`).
        name: String,
        /// Field DSL tokens, each `name:Type`.
        fields: Vec<String>,
        /// Add a `CREATE UNIQUE INDEX` for this field. Repeatable. Mirrors
        /// the DSL's inline `:unique` modifier (`email:String:unique`).
        #[arg(long, value_name = "FIELD")]
        unique: Vec<String>,
        /// Add a `deleted_at` column and use soft-delete in the repository.
        #[arg(long)]
        soft_delete: bool,
        /// Primary-key type: `bigint` (default) or `uuid`.
        #[arg(long, value_name = "TYPE")]
        id: Option<String>,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate an empty Diesel migration directory.
    ///
    /// When the migration name follows the `Add<Field>To<Table>` or
    /// `Remove<Field>From<Table>` convention, the generator emits the
    /// matching `ALTER TABLE` statements automatically. Accepts the same
    /// field DSL as `generate model`/`scaffold`, including `enum{a,b,c}`
    /// (emits `TEXT` + a `CHECK` constraint) and `:unique` (emits a `CREATE
    /// UNIQUE INDEX`) — quote the token in bash/zsh.
    Migration {
        /// Migration name (`PascalCase` or `snake_case`).
        name: String,
        /// Field DSL tokens — only used for `Add…To…` / `Remove…From…` names.
        fields: Vec<String>,
        /// Add a `CREATE UNIQUE INDEX` for this field. Repeatable. Mirrors
        /// the DSL's inline `:unique` modifier (`email:String:unique`).
        #[arg(long, value_name = "FIELD")]
        unique: Vec<String>,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Add a component to the UI crate that `autumn new --ui` writes.
    ///
    /// Creates `src/components/<name>.rs` with a view model, the markup and
    /// a fixture, and registers it in `src/components/mod.rs`. Run it in the
    /// app or in the UI crate. `autumn dev --ui` shows the new fixture.
    Ui {
        /// Component name (`snake_case` or `PascalCase`, e.g. `price_tag`).
        name: String,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate a one-off operational `#[task]` skeleton.
    Task {
        /// Task function name (`snake_case`, e.g. `cleanup_users`).
        name: String,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Scaffold a `#[job]` background-job handler, args struct,
    /// `src/jobs/mod.rs` aggregator, and `.jobs(jobs::registered_jobs())`
    /// registration in `src/main.rs`.
    ///
    /// Creates:
    ///
    /// - `src/jobs/<snake>.rs` — `<Pascal>Args` struct + `#[job]` handler
    ///   \+ commented enqueue snippet + smoke test
    /// - `src/jobs/mod.rs` — created/updated with `pub mod` and
    ///   idempotent `registered_jobs()` aggregator
    /// - `src/main.rs` — `mod jobs;` + `.jobs(jobs::registered_jobs())`
    /// - `Cargo.toml` — `serde` dependency added if missing
    ///
    /// The `#[job]` macro generates a companion struct `<Pascal>Job` with
    /// `NAME`, `enqueue`, `enqueue_in`, and `enqueue_at` methods.
    ///
    /// Example:
    ///
    ///   autumn generate job `SendWelcomeEmail` `user_id:i64` `email:String`
    #[command(verbatim_doc_comment)]
    Job {
        /// Job name (`PascalCase` or `snake_case`, e.g. `SendWelcomeEmail`).
        name: String,
        /// Fields for the args struct in `name:Type` format
        /// (e.g. `user_id:i64 email:String`).
        fields: Vec<String>,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Scaffold a `#[mailer]` struct, HTML+text templates, preview
    /// registration, and a smoke test.
    ///
    /// Creates:
    ///   - `src/mailers/<snake>.rs`        — mailer struct + `#[mailer]` impl
    ///   - `templates/mailers/<snake>.html` — HTML template placeholder
    ///   - `templates/mailers/<snake>.txt`  — plain-text template placeholder
    ///   - `src/mailers/mod.rs`             — created/updated with `pub mod`
    ///   - `tests/<snake>_mailer.rs`        — smoke test
    ///   - `src/main.rs`                   — wired into dev preview registry
    ///   - `Cargo.toml`                    — `"mail"` feature added to autumn-web
    ///
    /// The `#[mailer]` macro generates `send_<name>` (async) and
    /// `deliver_later_<name>` (fire-and-forget) from each method in the impl.
    ///
    /// Example:
    ///
    ///   autumn generate mailer Welcome
    #[command(verbatim_doc_comment)]
    Mailer {
        /// Mailer name (`PascalCase` or `snake_case`, e.g. `Welcome`).
        name: String,
        /// Opt into RFC 8058 one-click List-Unsubscribe for the given logical
        /// list / suppression scope (e.g. `weekly_digest`). Scaffolds the
        /// `#[mailer(list_unsubscribe = "...")]` attribute and a
        /// `mail_unsubscribes` suppression migration. Use only for bulk mail
        /// (newsletters, digests, drip campaigns) — never for password resets,
        /// MFA codes, or security alerts.
        #[arg(long, value_name = "SCOPE")]
        list_unsubscribe: Option<String>,
        /// Opt out of the shared mailer layout. By default the generator wraps
        /// the per-mailer body fragment in `templates/mailers/_layout.html` and
        /// `_layout.txt` at build time. Use `--no-layout` for one-line plaintext
        /// notifications or fully-custom HTML that must not inherit the shared
        /// document shell.
        #[arg(long)]
        no_layout: bool,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate a record-level authorization `Policy` and companion `Scope`
    /// for an existing model.
    ///
    /// Creates:
    ///   - `src/policies/<snake>.rs` — `<Pascal>Policy` (`Policy<<Pascal>>`) and
    ///     `<Pascal>Scope` (`Scope<<Pascal>>`)
    ///   - `src/policies/mod.rs`     — created/updated with `pub mod`
    ///   - `src/main.rs`             — `mod policies;` + `.policy(...)`/`.scope(...)`
    ///     wired into the app builder
    ///
    /// When an owner column (`user_id`, `author_id`, or `owner_id`) is present,
    /// the generated `can_update`/`can_delete` allow the record owner or an
    /// `admin`, and the scope filters lists to the current user's rows.
    ///
    /// When NO owner column is detected there is no ownership rule to emit, so
    /// `can_update`/`can_delete` fall back to an authentication check under a
    /// `SECURITY TODO` marker: any signed-in user may update or delete any row.
    /// That is a placeholder, not a policy — replace it with a real per-record
    /// rule before production. (The `Scope` does deny by default: it lists no
    /// rows until its own `TODO` filter is written.)
    ///
    /// Requires the target model to already exist (`src/models/<snake>.rs`).
    /// Run `autumn generate model <Pascal>` (or `scaffold`) first.
    ///
    /// Example:
    ///
    ///   autumn generate policy Post
    #[command(verbatim_doc_comment)]
    Policy {
        /// Model name (`PascalCase` or `snake_case`, e.g. `Post`).
        name: String,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate team membership: organizations, roles (Owner/Admin/Member),
    /// and email invitations (issue #1261).
    ///
    /// Composes already-stable primitives — `#[repository(tenant_scoped)]`
    /// (issue #695), the session `"role"` key (issue #496), and the Mail
    /// stack (`#[mailer]`) — rather than introducing a new authorization
    /// mechanism. Takes no name: it always emits the same fixed
    /// `Organization`/`Membership`/`Invitation` set.
    ///
    /// Creates:
    ///   - `src/teams/`              — models, schema, repositories, role
    ///     guard, invitation mailer, and route handlers
    ///   - `migrations/<timestamp>_create_teams/` — organizations,
    ///     memberships, invitations tables
    ///   - `src/main.rs`             — `mod teams;` + routes wired into the
    ///     app builder
    ///   - `Cargo.toml`              — `"mail"` feature added to `autumn-web`
    ///
    /// Does NOT generate `routes/auth.rs` — your app's own login/signup
    /// already exists. See `docs/generate-teams.md` for the two-line
    /// integration seam, or `examples/teams` for a fully-wired reference app.
    ///
    /// Example:
    ///
    ///   autumn generate teams
    #[command(verbatim_doc_comment)]
    Teams {
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Scaffold a real-time channel: a pub/sub handler over the built-in
    /// `Channels` API, an htmx SSE live view (default) or a raw `#[ws]`
    /// socket handler, `main.rs` route wiring, and an in-process smoke test.
    ///
    /// Creates:
    ///
    /// - `src/channels/<snake>.rs` — channel handler(s) subscribing/
    ///   publishing through the existing `Channels` API
    /// - `src/channels/mod.rs`     — created/updated with `pub mod`
    /// - `src/main.rs`             — `mod channels;` + route registration
    /// - `tests/<snake>_channel.rs` — smoke test that publishes a message
    ///   and asserts a subscriber receives it
    /// - `Cargo.toml`              — `"ws"` feature added to autumn-web
    ///   (+ transport-specific deps and dev-deps)
    ///
    /// SSE-over-htmx is the default transport (zero client JS authored by
    /// the user). Pass `--ws` for a raw `#[ws]` WebSocket handler instead.
    ///
    /// Example:
    ///
    ///   autumn generate channel Chat
    #[command(verbatim_doc_comment)]
    Channel {
        /// Channel name (`PascalCase` or `snake_case`, e.g. `Chat`).
        name: String,
        /// Use SSE-over-htmx transport (default when neither flag is given).
        #[arg(long, conflicts_with = "ws")]
        sse: bool,
        /// Emit a raw `#[ws]` WebSocket handler instead of the SSE view.
        #[arg(long)]
        ws: bool,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Scaffold the in-app notification feed: a `notifications` table
    /// migration, notify/feed/unread-count/mark-read routes over the built-in
    /// `Notifications` extractor, `main.rs` route wiring, and an in-process
    /// smoke test.
    ///
    /// Notifications are a fixed, single-instance resource (the framework's
    /// `Notifications` extractor reads one conventional `notifications`
    /// table), so this command takes no name argument.
    ///
    /// Creates:
    ///
    /// - `migrations/<ts>_create_notifications/` — backend-aware table DDL
    /// - `src/notifications.rs`  — notify / feed / unread-count / mark-read /
    ///   mark-all-read route handlers
    /// - `src/main.rs`           — `mod notifications;` + route registration
    /// - `tests/notifications_feed.rs` — smoke test over the in-process
    ///   `TestApp` (no database needed: memory-store fallback)
    /// - `Cargo.toml`            — `serde`/`serde_json` deps and the tokio
    ///   dev-dependency test features
    ///
    /// Example:
    ///
    ///   autumn generate notifications
    #[command(verbatim_doc_comment)]
    Notifications {
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate a complete browser authentication flow: signup, login, logout,
    /// account/profile, forgot-password, and reset-password.
    ///
    /// The generated code uses Autumn's existing session, CSRF, password
    /// hashing, and mail primitives. Only password digests and reset-token
    /// digests are stored — raw secrets are never persisted or logged.
    ///
    /// Pass `--oauth` to additionally scaffold OAuth2/OIDC social-login handlers
    /// for the listed providers (google, github, microsoft are built-in presets;
    /// custom providers are configurable via `autumn.toml`).
    ///
    /// Examples:
    ///
    ///   autumn generate auth User
    ///   autumn generate auth User --oauth github,google
    ///   autumn generate auth User --roles
    #[command(verbatim_doc_comment)]
    Auth {
        /// Model name (`PascalCase` or `snake_case`, e.g. `User`).
        name: String,
        /// Comma-separated OAuth2/OIDC providers to scaffold
        /// (e.g. `github,google` or `github,google,microsoft`).
        /// Adds redirect + callback handlers, an `oauth_identities` migration,
        /// the `oauth2` feature on `autumn-web`, and `docs/guide/oauth.md`.
        #[arg(long, value_delimiter = ',', value_name = "PROVIDER")]
        oauth: Vec<String>,
        /// Scaffold optional TOTP two-factor authentication (off by default).
        /// Adds `totp_secret_encrypted` / `totp_enabled` columns to the user
        /// model, a `recovery_codes` table, enrollment + login-verify handlers,
        /// encrypted-at-rest secrets, single-use recovery codes, and generated
        /// 2FA integration tests.
        #[arg(long)]
        totp: bool,
        /// Scaffold `WebAuthn` passkey authentication (off by default).
        /// Adds a `webauthn_credentials` table, ceremony handlers for
        /// register/login begin+finish, a passkey list/revoke surface,
        /// Maud templates with navigator.credentials JS, and integration tests.
        #[arg(long)]
        passkeys: bool,
        /// Scaffold passwordless email magic-link login (off by default).
        /// Adds a `magic_link_tokens` table, request → email → verify routes
        /// (`/login/magic`, `/login/magic/verify`), a rate-limited request
        /// endpoint, single-use SHA-256-digest tokens with a configurable TTL,
        /// and generated integration tests. Composable with `--oauth`,
        /// `--passkeys`, and `--totp`.
        #[arg(long = "magic-link")]
        magic_link: bool,
        /// Scaffold account roles (off by default). Adds a nullable `role`
        /// column that each sign-in copies to `session["role"]`, the key that
        /// `#[secured("admin")]` and `autumn-admin-plugin` read. No form sets
        /// it. Composable with `--oauth`, `--passkeys`, `--totp` and
        /// `--magic-link`.
        #[arg(long)]
        roles: bool,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate an `AdminModel` adapter for an existing model so it can be
    /// managed through `autumn-admin-plugin`.
    ///
    /// Requires the target model to already exist (`src/models/<snake>.rs`).
    /// Run `autumn generate model` or `autumn generate scaffold` first.
    ///
    /// The generator derives sensible field metadata (widget kinds, searchable,
    /// filterable, readonly) from the field-type DSL and lets you refine
    /// individual fields with `--hidden`, `--readonly`, `--password`, or
    /// `--exclude`.
    ///
    /// Example:
    ///
    ///   autumn generate admin Post title:String body:Text published:bool
    #[command(verbatim_doc_comment)]
    Admin {
        /// Model name (`PascalCase` or `snake_case`, e.g. `Post`).
        name: String,
        /// Field DSL tokens, each `name:Type` — same syntax as `scaffold`.
        fields: Vec<String>,
        /// Render this field as `AdminFieldKind::Hidden`. Repeatable.
        #[arg(long, value_name = "FIELD")]
        hidden: Vec<String>,
        /// Mark this field as read-only (`.readonly()`). Repeatable.
        #[arg(long, value_name = "FIELD")]
        readonly: Vec<String>,
        /// Render this field as `AdminFieldKind::Password`. Repeatable.
        #[arg(long, value_name = "FIELD")]
        password: Vec<String>,
        /// Render this field as a `Select` dropdown. Provide option values as
        /// `field=val1,val2,…`; the bare `field` form emits an empty
        /// placeholder. Repeatable.
        ///
        /// Example: `--select status=draft,published,archived`
        #[arg(long, value_name = "FIELD[=VAL1,VAL2,...]")]
        select: Vec<String>,
        /// Exclude this field from the generated adapter entirely. Repeatable.
        #[arg(long, value_name = "FIELD")]
        exclude: Vec<String>,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate an `#[inbound_mail]` handler skeleton for receiving email via
    /// provider webhooks (Mailgun, SES, or generic RFC 5322).
    ///
    /// Creates:
    ///   - `src/inbound_mailers/<snake>.rs`  — handler with `#[inbound_mail]` macro
    ///   - `src/inbound_mailers/mod.rs`      — created/updated with `pub mod`
    ///   - `tests/<snake>_inbound_mail.rs`   — integration smoke test
    ///   - `src/main.rs`                    — wired into `InboundMailRouter`
    ///   - `Cargo.toml`                     — `inbound-mailgun` feature added
    ///
    /// Example:
    ///
    ///   autumn generate inbound-mail Support
    ///   autumn generate inbound-mail Support --dry-run
    #[command(name = "inbound-mail", verbatim_doc_comment)]
    InboundMail {
        /// Handler name (`PascalCase` or `snake_case`, e.g. `Support`).
        name: String,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate a signed, replay-protected inbound webhook endpoint for a
    /// third-party provider (Stripe, GitHub, Slack, or a generic HMAC source).
    ///
    /// The handler takes the shipped `SignedWebhook` extractor — signature
    /// verification, raw-body capture, timestamp tolerance, replay rejection,
    /// and secret rotation are the framework's, never hand-rolled.
    ///
    /// Creates:
    ///   - `src/webhooks/<snake>.rs` — `#[post]` handler, event dispatch, and tests
    ///   - `src/webhooks/mod.rs`     — created/updated with `pub mod`
    ///   - `src/main.rs`             — `mod webhooks;` + the route in `routes![...]`
    ///   - `autumn.toml`             — endpoint stub, replay backend, exemptions
    ///   - `Cargo.toml`              — `serde_json` + tokio test features
    ///
    /// Example:
    ///
    ///   autumn generate webhook stripe Payments
    ///   autumn generate webhook github Repo --path /hooks/github
    ///   autumn generate webhook stripe Payments --dry-run
    #[command(verbatim_doc_comment)]
    Webhook {
        /// Provider preset: `stripe`, `github`, `slack`, or `generic`.
        provider: String,
        /// Endpoint name (`PascalCase` or `snake_case`, e.g. `Payments`).
        name: String,
        /// Route path for the endpoint (default: `/webhooks/<provider>`).
        #[arg(long, value_name = "PATH")]
        path: Option<String>,
        /// Environment variable holding the signing secret
        /// (default: `<PROVIDER>_WEBHOOK_SECRET`).
        #[arg(long, value_name = "VAR")]
        secret_env: Option<String>,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate a system-test skeleton under `tests/system/`.
    ///
    /// The generated test is gated behind `#[cfg(feature = "system-tests")]` and
    /// marked `#[ignore]` by default so it only runs when Chromium is available.
    ///
    /// Example:
    ///
    ///   autumn generate system-test NAME
    ///   autumn generate system-test NAME --dry-run
    ///
    /// After generation, run with:
    ///
    ///   cargo test --features system-tests --test NAME -- --include-ignored
    #[command(name = "system-test", verbatim_doc_comment)]
    SystemTest {
        /// Test name (`PascalCase` or `snake_case`, e.g. `TodoFlow`).
        name: String,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Scaffold an installable Progressive Web App (manifest, service worker,
    /// icons, and layout meta tags).
    ///
    /// Creates:
    ///   - `static/manifest.webmanifest` — Web App Manifest (served as application/manifest+json)
    ///   - `static/service-worker.js`    — Offline-shell service worker
    ///   - `static/icons/icon.svg`       — Placeholder icon (replace with real PNG for full compat)
    ///   - `static/icons/maskable-icon.svg` — Maskable icon variant
    ///   - `src/main.rs`                 — Route handlers + PWA `<link>`/`<meta>` tags in layout
    ///   - `tests/system/pwa_smoke.rs`   — Smoke test for manifest content-type + SW registration
    ///
    /// Example:
    ///
    ///   autumn generate pwa
    ///   autumn generate pwa --dry-run
    #[command(verbatim_doc_comment)]
    Pwa {
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Scaffold a Tauri desktop wrapper that ships the autumn app as a native installer.
    ///
    /// Uses the **sidecar model**: the autumn server binary runs as a supervised child
    /// of the Tauri shell, and the webview loads the app from a free loopback port.
    /// The existing autumn app (routes, Maud/htmx, sessions) runs unmodified.
    ///
    /// The sidecar is built with `autumn-web/embed-assets` (#1004) and
    /// `autumn-web/managed-pg-bundled` (#1119) so the packaged desktop app needs
    /// no separately-installed database or loose asset files.
    ///
    /// Creates:
    ///   - `src-tauri/`                 — standalone Tauri shell crate
    ///   - `src-tauri/tauri.conf.json`  — Tauri v2 config (productName, bundle, sidecar)
    ///   - `src-tauri/src/lib.rs`       — sidecar lifecycle glue (ephemeral port,
    ///     /health polling, kill-on-close)
    ///   - `src-tauri/icons/`           — placeholder icons for immediate buildability
    ///   - `src-tauri/stage-sidecar.sh` — build + stage the sidecar (Unix)
    ///   - `src-tauri/stage-sidecar.ps1`— build + stage the sidecar (Windows)
    ///
    /// With `--remote-url <URL>` the generator instead scaffolds a **mobile
    /// thin client** (issue #1506): no sidecar — the webview loads the given
    /// remote HTTPS Autumn server directly, and a `capabilities/remote-app.json`
    /// grants that origin access to the notification/biometric/store plugins.
    ///
    /// Example:
    ///
    ///   autumn generate tauri
    ///   autumn generate tauri --dry-run
    ///   autumn generate tauri --remote-url <https://app.example.com>
    #[allow(clippy::doc_markdown)]
    #[command(verbatim_doc_comment)]
    Tauri {
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
        /// Scaffold a mobile thin client whose webview loads this remote HTTPS
        /// URL instead of a local sidecar (plain http allowed for localhost dev).
        #[arg(long, value_name = "URL")]
        remote_url: Option<String>,
    },
    /// Scaffold a Tauri mobile shell (iOS/Android) that runs the autumn server in-process.
    ///
    /// Uses the **in-process model** (issue #1507, Option B): mobile sandboxes forbid
    /// spawning child processes, so — unlike the desktop sidecar of `generate tauri` —
    /// the Autumn Axum server runs on a background thread inside the app process
    /// itself, connecting to a REMOTE Postgres database over the device network.
    ///
    /// Also extracts your app's `src/main.rs` into `src/lib.rs::serve()` (only when
    /// the stock scaffold layout is detected; skipped with a warning otherwise) so
    /// the shell crate can call the server as a library.
    ///
    /// Creates:
    ///   - `src-tauri/`                 — standalone Tauri mobile shell crate
    ///     (staticlib/cdylib; no externalBin, no sidecar, no staging scripts)
    ///   - `src-tauri/src/lib.rs`       — spawns the server thread inside
    ///     `tauri::Builder::default().setup(...)`, polls /health, then opens the
    ///     webview at `http://127.0.0.1:<port>`
    ///   - `src-tauri/icons/`           — placeholder icons for immediate buildability
    ///
    /// See docs/guide/tauri-mobile-in-process.md for mobile sandboxing restrictions,
    /// remote-Postgres pool tuning for flaky networks, and App Store compliance.
    ///
    /// Example:
    ///
    ///   autumn generate tauri-mobile
    ///   autumn generate tauri-mobile --offline-sync
    ///   autumn generate tauri-mobile --dry-run
    #[command(verbatim_doc_comment)]
    TauriMobile {
        /// Wire offline-first local storage + background sync (issue #1508):
        /// app data lives in a `SyncStore`-backed `SQLite` file inside the app
        /// sandbox and a background `SyncEngine` syncs it with the remote
        /// deployment's `/sync` endpoints whenever the network allows. Adds
        /// the `offline-sync` feature (on `autumn-web`) to the app crate and
        /// mounts the server-side sync router in the extracted `serve()`.
        /// See docs/guide/tauri-mobile-offline-sync.md. Pass the same flag to
        /// `autumn destroy tauri-mobile` so the recomputed plan matches.
        #[arg(long)]
        offline_sync: bool,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Scaffold a multi-step form wizard with session-backed state and per-step validation.
    ///
    /// Emits step structs, GET + POST handlers, progress rendering, commit and
    /// cancel handlers, and a generated integration test.  All step state is
    /// persisted through the existing `Session` under namespaced keys.
    ///
    /// Example:
    ///
    ///   autumn generate wizard checkout shipping payment review
    #[command(verbatim_doc_comment)]
    Wizard {
        /// Wizard name (`snake_case` or `PascalCase`, e.g. `checkout`).
        name: String,
        /// Ordered list of step names (`snake_case`, e.g. `shipping payment review`).
        steps: Vec<String>,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate a handler-only, non-CRUD route module (no model, migration, or
    /// database).
    ///
    /// Each action maps to `/<controller>/<action>`, except an action literally
    /// named `index`, which maps to `/<controller>`. Under `--api` the prefix is
    /// `/api/<controller>[/<action>]`.
    ///
    /// Actions default to GET; request another method with `action:method`
    /// (method ∈ get, post, put, patch, delete), e.g. `submit:post`.
    ///
    /// HTML mode (default) emits Maud stub views returning HTTP 200; `--api`
    /// emits JSON actions with no view stubs. Re-running against an existing
    /// controller fails without `--force`.
    ///
    /// Example:
    ///
    ///   autumn generate controller pages home about contact
    #[command(verbatim_doc_comment)]
    Controller {
        /// Controller name (`snake_case` or `PascalCase`, e.g. `pages`).
        name: String,
        /// Action names, each optionally suffixed with `:method`
        /// (e.g. `home`, `submit:post`, `index`).
        #[arg(required = true)]
        actions: Vec<String>,
        /// Emit JSON actions (no HTML/Maud views).
        #[arg(long)]
        api: bool,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Generate model, migration, repository, HTML routes, smoke test, and
    /// register the new routes in `src/main.rs`.
    ///
    /// Field types: String, Text, i32, i64, bool, f32, f64, Uuid, Timestamp
    /// (alias `DateTime`), `CivilDateTime` (alias `NaiveDateTime`), Date,
    /// `Vec<u8>`/Bytea, Attachment, references, `enum{a,b,...}`, `Option<...>`.
    ///
    /// `field:references` scaffolds a foreign key (`field_id BIGINT
    /// REFERENCES <table>(id)` plus an index), e.g.
    /// `autumn generate scaffold Comment body:Text post:references`.
    ///
    /// `field:enum{a,b,c}` scaffolds a closed-set column: a generated Rust
    /// enum, a `CHECK` constraint, a `<select>` form widget, and
    /// request-boundary validation that rejects an out-of-set value with a
    /// 400. Quote the token in bash/zsh (see `generate model --help`).
    ///
    /// `field:Type:unique` (e.g. `email:String:unique`) scaffolds a `CREATE
    /// UNIQUE INDEX`, a derived `find_by_<field>` repository lookup, and a
    /// create/update handler that renders a duplicate submission as an
    /// inline "already exists" field error (HTTP 422) instead of a 500.
    /// `--unique FIELD` is the flag-based equivalent. The inline-error
    /// handling is HTML-only: an `--api` scaffold still gets the `CREATE
    /// UNIQUE INDEX` and the `find_by_<field>` lookup, but its JSON CRUD
    /// routes are auto-generated by `#[repository]`, and a duplicate
    /// create/update there still 500s (out of scope for this slice).
    ///
    /// `field:String{encrypted}` scaffolds an at-rest encrypted column: the
    /// model field gets `#[encrypted]`, so the value is a base64 AES-256-GCM
    /// envelope on disk and a plain `String` in Rust; the migration column is
    /// unbounded `TEXT`, sized for the envelope. Use
    /// `{encrypted:deterministic}` when the column still needs
    /// `find_by`/`exists_by` lookups or a UNIQUE index — randomized ciphertext
    /// can never match an equality predicate, so pairing it with
    /// `:unique`/`--unique`/`--query`/`--index` is refused at generate time.
    /// The generated admin redacts the column, the index list renders
    /// `••••••••` (unsorted) and the CSV export omits it; the show view and
    /// edit form still render the value. `String`/`Text` and non-null only.
    /// Requires key material under `[active_record_encryption]`: run
    /// `autumn credentials edit`. Quote the token in bash/zsh (brace
    /// expansion), e.g.
    /// `autumn generate scaffold Account 'api_token:String{encrypted}'` or
    /// `autumn generate scaffold Account 'email:String{encrypted:deterministic}:unique'`.
    Scaffold {
        /// Resource name (`PascalCase` or `snake_case`, e.g. `Post`).
        name: String,
        /// Field DSL tokens, each `name:Type`.
        fields: Vec<String>,
        /// Add `#[indexed]` and a SQL index for this field. Repeatable.
        #[arg(long, value_name = "FIELD")]
        index: Vec<String>,
        /// Add a `CREATE UNIQUE INDEX` and a derived `find_by_<field>`
        /// repository lookup for this field. Repeatable. Mirrors the DSL's
        /// inline `:unique` modifier (`email:String:unique`).
        #[arg(long, value_name = "FIELD")]
        unique: Vec<String>,
        /// Add a validator rule, e.g. `url=url` or `title=length:min=1,max=200`.
        #[arg(long, value_name = "FIELD=RULE")]
        validate: Vec<String>,
        /// Add `#[default]` and a SQL default, e.g. `alive=true`.
        #[arg(long, value_name = "FIELD=VALUE")]
        default: Vec<String>,
        /// Add a derived repository query, e.g. `find_by_tag:tag`.
        #[arg(long, value_name = "METHOD:FIELD")]
        query: Vec<String>,
        /// Load scaffold metadata from a TOML config file (e.g. `autumn.generate.toml`).
        /// CLI flags take precedence over values in the config file.
        #[arg(long, value_name = "PATH")]
        config: Option<std::path::PathBuf>,
        /// Add a `deleted_at` column and use soft-delete in the repository.
        #[arg(long)]
        soft_delete: bool,
        /// Primary-key type: `bigint` (default) or `uuid`.
        #[arg(long, value_name = "TYPE")]
        id: Option<String>,
        /// Scaffold a JSON-only API resource (no HTML/Maud views, mount CRUD endpoints).
        #[arg(long)]
        api: bool,
        /// Generate shard-aware handlers: uses `ShardedDb` instead of `Db` and
        /// calls `from_shard(&db)` on generated repositories.
        #[arg(long)]
        sharded: bool,
        /// The model field used as the sharding key (e.g. `tenant_id`).
        /// Defaults to `tenant_id` if that field is present, otherwise `id`.
        #[arg(long, value_name = "FIELD")]
        shard_key: Option<String>,
        /// Emit `broadcasts = true` on the repository, a `LiveFragment` impl,
        /// an SSE stream route, and an SSE-wired list container in the index view.
        #[arg(long)]
        live: bool,
        /// Emit per-field inline validation endpoints and `hx-post` attributes on
        /// form inputs (implies `--live`).
        #[arg(long)]
        live_validation: bool,
        /// Skip generating a record-level authorization `Policy`/`Scope` for the
        /// resource. By default the scaffold generates and registers a policy;
        /// with an owner column (`user_id`/`author_id`/`owner_id`) it also
        /// authorizes the mutating HTML handlers and scopes the index. Pass
        /// `--no-policy` to keep the older `#[secured]`-only output. Ignored for
        /// `--api` scaffolds, which never generate a policy.
        #[arg(long)]
        no_policy: bool,
        /// Bind this resource to a parent as its child (issue #1323), e.g.
        /// `--belongs-to Post` alongside a `post:references` column. Adds a
        /// nested read route (`GET /posts/{post_id}/comments`), a nested create
        /// route that takes the foreign key from the path instead of the
        /// submitted body, a children list + inline "add" form on the parent's
        /// generated show view, and back-links in both directions. The parent
        /// must already be scaffolded, and must be an `id`-keyed resource whose
        /// `show` view is the one the flat scaffold generated (not `slug`-keyed,
        /// not carrying a `:states(...)` column, not hand-rewritten). Not
        /// supported with `--api`, `--live`, `--live-validation`, `--sharded`,
        /// an `Attachment` column, or a nullable/self-referential parent
        /// reference.
        #[arg(long, value_name = "PARENT")]
        belongs_to: Option<String>,
        /// Maintain a `{child}_count` column on the parent (issue #1325).
        /// Requires `--belongs-to`. Adds `counter_cache` to the generated
        /// child model's `#[belongs_to(...)]`, so the child repository keeps
        /// `{parent}.{child}_count` current atomically and in the same
        /// transaction as each insert/delete, and emits a migration adding
        /// `{child}_count BIGINT NOT NULL DEFAULT 0` to the parent's table.
        #[arg(long)]
        counter_cache: bool,
        /// Make these text fields full-text searchable (issue #1319): comma-
        /// separated or repeatable, e.g. `--searchable title,body`. Adds
        /// `#[searchable]` to the model, `searchable` to the repository, a
        /// `search_vector` migration, and a wired search box in the index view.
        #[arg(long, value_name = "FIELD,FIELD", value_delimiter = ',')]
        searchable: Vec<String>,
        /// Emit i18n-ready views (issue #1349): every page title, heading,
        /// button, link, and field label in the generated HTML views becomes a
        /// `t!(locale, "key")` lookup, each view handler takes the `Locale`
        /// extractor, and the referenced keys are written to `i18n/en.ftl` with
        /// their English values — so an `en` app renders identically and adding
        /// a locale means translating a `.ftl`, not editing Rust. Also enables
        /// autumn-web's `i18n` feature, adds `[i18n]` to `autumn.toml`, and
        /// wires `.i18n_auto()` into `main.rs`. Composes with `--searchable`,
        /// `--soft-delete`, and `--sharded`; `--api` scaffolds render no labels,
        /// so the flag is a no-op there. Not supported with `--live`,
        /// `--live-validation`, or `--belongs-to`.
        #[arg(long)]
        i18n: bool,
        /// Emit a CSV import surface (issue #1393): a `GET /<plural>/import`
        /// upload form and a `POST /<plural>/import` handler that parses the
        /// uploaded multipart CSV, previews it with `import_csv` in
        /// `ImportMode::DryRun` — reporting total rows, rows that would
        /// insert, and a per-row error list with line numbers — and only
        /// writes when the submit explicitly confirms a commit, through the
        /// repository's transactional `save_many_skip_invalid`. Decodes rows
        /// against the same `CsvSchema` impl the CSV export emits, so it is
        /// honoured wherever that export is: not for `--api`, `--live`,
        /// `--sharded`, an owner-scoped `--live-validation` scaffold, or a model
        /// with an at-rest `#[encrypted]` column (the export omits that column
        /// but the form requires it) — the generator warns and emits nothing
        /// there. Composes with `--i18n`, `--searchable`, `--soft-delete`,
        /// `--belongs-to` and `--counter-cache`, and enables autumn-web's
        /// `multipart` feature. Insert-only: every row becomes a NEW record.
        #[arg(long)]
        import: bool,
        /// Make the resource a schema.org type, e.g. `--schema-org Recipe`.
        /// The show view renders a `<script type="application/ld+json">`
        /// block of that type from the columns named after its properties
        /// (`date_published` is `datePublished`; `offers_price` is
        /// `offers.price`). With no fields given, the type's required and
        /// recommended properties become the fields. See `autumn schema-org
        /// show <Type>`. Not supported with `--api`.
        #[arg(long, value_name = "TYPE")]
        schema_org: Option<String>,
        /// Bind a column to a schema.org property the names do not match,
        /// e.g. `--schema-org-map cost=offers.price`. Repeatable. Needs
        /// `--schema-org`.
        #[arg(long, value_name = "COLUMN=PROPERTY")]
        schema_org_map: Vec<String>,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
    /// Scaffold an installable/conformant plugin crate.
    ///
    /// Creates:
    ///   - `<target-dir>/Cargo.toml`       — plugin crate cargo file
    ///   - `<target-dir>/src/lib.rs`       — main plugin implementation
    ///   - `<target-dir>/README.md`        — installation & setup documentation
    ///   - `<target-dir>/tests/conformance.rs` — conformance tests verification
    ///
    /// Example:
    ///
    ///   autumn generate plugin custom-auth
    ///   autumn generate plugin custom-auth --path custom/path
    #[command(verbatim_doc_comment)]
    Plugin {
        /// Plugin name (`snake_case` or `kebab-case`, e.g. `admin` or `custom-auth`).
        name: String,
        /// Custom destination path for the generated plugin (defaults to `autumn-<name>-plugin` in the project root).
        #[arg(long)]
        path: Option<String>,
        /// Print the file plan and exit without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
    },
}
